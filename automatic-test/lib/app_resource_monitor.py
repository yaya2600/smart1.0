"""lib/app_resource_monitor.py — 单 exe SmartLink 的 CPU / RSS 采样。

P6d 4.4：v2 只有 ``SmartLink.exe`` 一个进程，不再有独立 teamserver。
本模块按进程映像名采样本机或远端（SSH）上的 SmartLink 资源占用，
供黑盒场景在 checkin 前后取点并做上限断言。

平台差异：

- POSIX：``pgrep -x <comm>`` 找 PID，``ps -p <pid> -o %cpu=,rss=`` 取数；
  ``%cpu`` 是进程生命周期内的平均 CPU（ps 的既有语义）。
- Windows：``tasklist /FI "IMAGENAME eq SmartLink.exe"`` 找 PID，
  再用 PowerShell ``Get-Process`` 读累计处理器秒数与工作集，
  按 ``CPU / 存活秒数 / 逻辑核数 * 100`` 折算成与 ps 同口径的平均 CPU%。
  单次采样要启动一次 PowerShell，约几百毫秒，只适合秒级以上的间隔。
- 远端：仅支持 Linux 目标，SSH 执行与 POSIX 相同的 pgrep / ps。
"""

from __future__ import annotations

import csv
import ipaddress
import os
import shlex
import subprocess
import threading
import time
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlparse

#: 默认进程映像名。P7 更名后改这里，或在 env.toml 用 ``[app].image_name`` 覆盖。
_DEFAULT_IMAGE_NAME = "SmartLink.exe"

#: 单次采样子进程超时（秒）。PowerShell 冷启动最慢，留足余量。
_SAMPLE_TIMEOUT_SECS = 10

#: SSH 连接超时默认值（秒），由 ``configure_ssh_connect_timeout`` 覆盖。
_SSH_CONNECT_TIMEOUT_SECS = 10

#: 远端 ``ps`` 子进程整体超时（秒）：包含 SSH 建连与命令执行。
_REMOTE_SAMPLE_TIMEOUT_SECS = 20

#: 默认 CPU 上限（百分比）。场景可经 ``[app].cpu_limit_pct`` 覆盖。
_DEFAULT_CPU_LIMIT_PCT = 80.0

#: 未配置时远端 SSH 端口。
_DEFAULT_SSH_PORT = 22


def configure_ssh_connect_timeout(secs: float) -> None:
    """应用 ``[timeouts].ssh_connect_secs``（由 test.py 启动时调用一次）。"""

    global _SSH_CONNECT_TIMEOUT_SECS
    _SSH_CONNECT_TIMEOUT_SECS = max(1, int(secs))


def _section(env: dict[str, Any], name: str) -> dict[str, Any]:
    """取 env.toml 的一段；缺失或类型不对时返回空表。"""
    sec = env.get(name)
    return sec if isinstance(sec, dict) else {}


def _first_setting(env: dict[str, Any], key: str) -> Any:
    """按 ``[app]`` → ``[teamserver]`` 的顺序取第一个非空配置值。

    ``[teamserver]`` 只是旧 profile 的兼容键（4.6 会从示例配置里删掉），
    新配置一律写 ``[app]``；两种写法同时存在时以 ``[app]`` 为准。
    """
    for name in ("app", "teamserver"):
        val = _section(env, name).get(key)
        if val is not None and str(val).strip():
            return val
    return None


def resolve_app_host(env: dict[str, Any]) -> str:
    """返回 SmartLink 预期运行的主机名或 IP。

    顺序：
      1. ``[app].host``（``[teamserver].host`` 兼容回退）
      2. ``[server].url`` 里的主机名
      3. 都没有时用 ``127.0.0.1``
    """
    explicit = _first_setting(env, "host")
    if explicit is not None:
        return str(explicit).strip()
    server = _section(env, "server")
    parsed = urlparse(str(server.get("url", "")))
    if parsed.hostname:
        return parsed.hostname
    return "127.0.0.1"


def is_loopback_host(host: str) -> bool:
    """判断 *host* 是否指向本机（回环地址）。"""
    h = host.strip()
    if not h:
        return True
    low = h.lower()
    if low in ("localhost", "127.0.0.1", "::1"):
        return True
    if (low.startswith("[") and low.endswith("]")) or ("::" in low):
        inner = low.strip("[]")
        if inner == "::1":
            return True
        try:
            addr = ipaddress.ip_address(inner)
            return addr.is_loopback
        except ValueError:
            pass
    try:
        addr = ipaddress.ip_address(h)
        return addr.is_loopback
    except ValueError:
        return False


def parse_ps_cpu_rss_line(text: str) -> tuple[float | None, int | None]:
    """解析 ``12.3  456789`` 形式的一行（``%cpu`` 与 ``rss``，单位 KB）。"""
    line = text.strip()
    if not line:
        return None, None
    # 只取第一行，丢弃可能存在的表头
    first = line.splitlines()[0].strip()
    parts = first.replace("\t", " ").split()
    if len(parts) < 2:
        return None, None
    try:
        return float(parts[0]), int(parts[1])
    except ValueError:
        return None, None


def parse_tasklist_pid(text: str, image_name: str) -> int | None:
    """从 ``tasklist /FO CSV /NH`` 输出里取第一个匹配映像名的 PID。

    匹配不到时 tasklist 会打印一条本地化提示（不以引号开头），直接跳过。
    """
    target = image_name.strip().lower()
    for raw in text.splitlines():
        line = raw.strip()
        if not line.startswith('"'):
            continue
        try:
            fields = next(csv.reader([line]))
        except (csv.Error, StopIteration):
            continue
        if len(fields) < 2:
            continue
        if fields[0].strip().lower() != target:
            continue
        try:
            return int(fields[1])
        except ValueError:
            continue
    return None


@dataclass
class AppSshConfig:
    """远端（Linux）采样所需的 SSH 参数。"""

    host: str
    user: str
    port: int
    key: str


@dataclass
class AppMonitorSettings:
    """``[app]`` 段解析出的监控选项。"""

    host: str
    cpu_limit_pct: float
    rss_limit_mb: float | None
    image_name: str = _DEFAULT_IMAGE_NAME
    ssh: AppSshConfig | None = None


def load_app_monitor_settings(
    env: dict[str, Any],
    *,
    default_cpu_limit_pct: float = _DEFAULT_CPU_LIMIT_PCT,
) -> AppMonitorSettings:
    """从 env.toml 读取 ``[app]`` 的资源上限与可选 SSH 配置。"""
    host = resolve_app_host(env)

    cpu_raw = _first_setting(env, "cpu_limit_pct")
    cpu_limit = float(cpu_raw) if cpu_raw is not None else default_cpu_limit_pct

    rss_raw = _first_setting(env, "rss_limit_mb")
    rss_limit_mb = float(rss_raw) if rss_raw is not None else None

    image_raw = _first_setting(env, "image_name")
    image_name = str(image_raw).strip() if image_raw is not None else _DEFAULT_IMAGE_NAME

    ssh_user = str(_first_setting(env, "ssh_user") or "").strip()
    ssh_key = str(_first_setting(env, "ssh_key") or "").strip()
    ssh_port_raw = _first_setting(env, "ssh_port")
    ssh_port = int(ssh_port_raw) if ssh_port_raw is not None else _DEFAULT_SSH_PORT

    ssh: AppSshConfig | None = None
    if ssh_user and ssh_key:
        ssh = AppSshConfig(host=host, user=ssh_user, port=ssh_port, key=ssh_key)

    return AppMonitorSettings(
        host=host,
        cpu_limit_pct=cpu_limit,
        rss_limit_mb=rss_limit_mb,
        image_name=image_name,
        ssh=ssh,
    )


def _image_comm(image_name: str) -> str:
    """把映像名换算成 pgrep 使用的 comm（去掉 ``.exe``）。"""
    name = image_name.strip()
    if name.lower().endswith(".exe"):
        name = name[:-4]
    return name or _DEFAULT_IMAGE_NAME


def _is_windows() -> bool:
    """当前解释器是否跑在 Windows 上（单测可打补丁替换）。"""
    return os.name == "nt"


def find_local_app_pid(image_name: str = _DEFAULT_IMAGE_NAME) -> int | None:
    """返回本机第一个匹配 *image_name* 的 PID，找不到返回 ``None``。"""
    if _is_windows():
        try:
            result = subprocess.run(
                ["tasklist", "/FI", f"IMAGENAME eq {image_name}", "/FO", "CSV", "/NH"],
                capture_output=True,
                text=True,
                timeout=_SAMPLE_TIMEOUT_SECS,
            )
        except (OSError, subprocess.TimeoutExpired):
            return None
        if result.returncode != 0:
            return None
        return parse_tasklist_pid(result.stdout, image_name)

    comm = _image_comm(image_name)
    try:
        result = subprocess.run(
            ["pgrep", "-x", comm],
            capture_output=True,
            text=True,
            timeout=_SAMPLE_TIMEOUT_SECS,
        )
        if result.returncode == 0:
            lines = result.stdout.strip().splitlines()
            if lines:
                return int(lines[0])
    except (OSError, ValueError, subprocess.TimeoutExpired):
        pass
    # pgrep 不可用时退回 ps；comm 字段做子串匹配，兼容 15 字符截断。
    try:
        result = subprocess.run(
            ["ps", "axo", "pid,comm,pcpu"],
            capture_output=True,
            text=True,
            timeout=_SAMPLE_TIMEOUT_SECS,
        )
        for line in result.stdout.splitlines():
            parts = line.split()
            if len(parts) >= 2 and comm in parts[1]:
                return int(parts[0])
    except (OSError, subprocess.TimeoutExpired):
        pass
    return None


def _windows_sample_command(pid: int) -> list[str]:
    """构造读取指定 PID 平均 CPU% 与工作集（KB）的 PowerShell 命令。

    CPU 口径与 Linux 的 ``ps -o %cpu`` 一致：进程生命周期内的平均值，
    单核满载记 100%，多线程可超过 100%，不再除以逻辑核数。
    """
    script = (
        f"$p=Get-Process -Id {int(pid)} -ErrorAction Stop;"
        "$e=((Get-Date)-$p.StartTime).TotalSeconds;"
        "$c=0.0;"
        "if($e -gt 0){$c=$p.CPU/$e*100};"
        "$ci=[Globalization.CultureInfo]::InvariantCulture;"
        "$c.ToString('F2',$ci)+' '+[math]::Floor($p.WorkingSet64/1KB).ToString($ci)"
    )
    return ["powershell", "-NoProfile", "-NonInteractive", "-Command", script]


def sample_local_app_cpu_rss(
    pid: int | None = None,
    image_name: str = _DEFAULT_IMAGE_NAME,
) -> tuple[float | None, int | None]:
    """采样本机 SmartLink 的 CPU% 与 RSS（KB）。

    *pid* 为空时按映像名查找；场景里已有进程句柄时优先直接传 PID，
    避免采样到上一轮残留实例。
    """
    if pid is None:
        pid = find_local_app_pid(image_name)
        if pid is None:
            return None, None

    if _is_windows():
        cmd = _windows_sample_command(pid)
    else:
        cmd = ["ps", "-p", str(pid), "-o", "%cpu=,rss="]

    try:
        result = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=_SAMPLE_TIMEOUT_SECS,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None, None
    if result.returncode != 0:
        return None, None
    return parse_ps_cpu_rss_line(result.stdout)


def _remote_ps_command(image_name: str) -> str:
    """远端 shell 片段：输出一行 ``%cpu rss_kb``，进程不存在时输出空。"""
    comm = _image_comm(image_name)
    return (
        f'pid=$(pgrep -x {comm} 2>/dev/null | head -n1); '
        f'if [ -n "$pid" ]; then ps -p "$pid" -o %cpu=,rss= --no-headers; fi'
    )


def sample_remote_app_cpu_rss(
    cfg: AppSshConfig,
    image_name: str = _DEFAULT_IMAGE_NAME,
) -> tuple[float | None, int | None]:
    """经 SSH 在 *cfg.host* 上执行 ``ps``；返回 CPU% 与 RSS（KB）。"""
    inner = _remote_ps_command(image_name)
    remote = "bash -lc " + shlex.quote(inner)
    try:
        result = subprocess.run(
            [
                "ssh",
                "-p",
                str(cfg.port),
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "BatchMode=yes",
                "-o",
                f"ConnectTimeout={_SSH_CONNECT_TIMEOUT_SECS}",
                "-i",
                cfg.key,
                f"{cfg.user}@{cfg.host}",
                remote,
            ],
            capture_output=True,
            text=True,
            timeout=_REMOTE_SAMPLE_TIMEOUT_SECS,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None, None
    if result.returncode != 0:
        return None, None
    return parse_ps_cpu_rss_line(result.stdout)


@dataclass
class ResourceSample:
    """一次 CPU / RSS 观察值（单调时钟时间戳 + 可选阶段标签）。"""

    monotonic_t: float
    cpu_pct: float
    rss_kb: int
    phase: str = ""


class AppResourceMonitor(threading.Thread):
    """SmartLink 资源占用的后台采样线程。

    模式：

    - **local**：目标主机是回环地址，按平台采样本机进程；
    - **remote**：目标主机非回环且配置了 SSH，远端 Linux 用 pgrep / ps；
    - **disabled**：非回环但没有 SSH 凭据，跳过采样并在 ``disable_reason`` 说明。

    不是 ``@dataclass`` —— :class:`threading.Thread` 要求实例可哈希。
    """

    def __init__(
        self,
        settings: AppMonitorSettings,
        *,
        interval: float = 5.0,
        pid: int | None = None,
    ) -> None:
        super().__init__(daemon=True)
        self._settings = settings
        self.interval = interval
        #: 调用方已知的进程 PID；为空时按映像名查找。
        self._pid = pid
        self._stop_event = threading.Event()
        self.samples: list[ResourceSample] = []
        self.max_cpu: float = 0.0
        self.max_rss_kb: int = 0
        self._mode: str = "disabled"
        self.disable_reason: str | None = None

    @property
    def mode(self) -> str:
        """``local`` | ``remote`` | ``disabled``。"""
        return self._mode

    def configure(self) -> None:
        """按设置选择采样模式（在 :meth:`start` 之前调用）。"""
        host = self._settings.host
        if is_loopback_host(host):
            self._mode = "local"
            self.disable_reason = None
            return
        if self._settings.ssh is None:
            self._mode = "disabled"
            self.disable_reason = (
                f"SmartLink host {host!r} 不是回环地址；如需远端资源监控，"
                "请在 env.toml 的 [app] 段配置 ssh_user 与 ssh_key（可省略监控）"
            )
            return
        self._mode = "remote"
        self.disable_reason = None

    def _sample_once(self) -> tuple[float | None, int | None]:
        if self._mode == "local":
            return sample_local_app_cpu_rss(self._pid, self._settings.image_name)
        if self._mode == "remote" and self._settings.ssh is not None:
            return sample_remote_app_cpu_rss(self._settings.ssh, self._settings.image_name)
        return None, None

    def run(self) -> None:
        while not self._stop_event.is_set():
            cpu, rss_kb = self._sample_once()
            self._record(cpu, rss_kb, phase="")
            self._stop_event.wait(self.interval)

    def _record(self, cpu: float | None, rss_kb: int | None, phase: str) -> None:
        """记录一次有效样本并更新峰值。"""
        if cpu is None or rss_kb is None:
            return
        self.samples.append(
            ResourceSample(
                monotonic_t=time.monotonic(),
                cpu_pct=cpu,
                rss_kb=rss_kb,
                phase=phase,
            )
        )
        if cpu > self.max_cpu:
            self.max_cpu = cpu
        if rss_kb > self.max_rss_kb:
            self.max_rss_kb = rss_kb

    def stop(self) -> None:
        self._stop_event.set()
        self.join(timeout=15)

    def take_edge_sample(self, phase: str) -> ResourceSample | None:
        """同步取一个边界样本（场景开始 / 结束各一次）。"""
        cpu, rss_kb = self._sample_once()
        if cpu is None or rss_kb is None:
            return None
        self._record(cpu, rss_kb, phase=phase)
        return self.samples[-1]


def format_samples_for_output(samples: list[ResourceSample]) -> str:
    """把样本列表格式化成一行，供场景 PASS / 失败信息引用。"""
    lines = []
    for s in samples:
        label = f"{s.phase} " if s.phase else ""
        lines.append(
            f"{label}t={s.monotonic_t:.3f} cpu={s.cpu_pct:.1f}% rss_mb={s.rss_kb / 1024:.1f}"
        )
    return "; ".join(lines) if lines else "(none)"


def assert_resource_limits(
    settings: AppMonitorSettings,
    max_cpu: float,
    max_rss_kb: int,
    had_samples: bool,
) -> list[str]:
    """返回超限错误文案列表；全部通过或没有样本时返回空列表。"""
    errors: list[str] = []
    if not had_samples:
        return errors
    if max_cpu > settings.cpu_limit_pct:
        errors.append(
            f"SmartLink CPU peaked at {max_cpu:.1f}% "
            f"(limit: {settings.cpu_limit_pct}%)"
        )
    if settings.rss_limit_mb is not None:
        max_rss_mb = max_rss_kb / 1024.0
        if max_rss_mb > settings.rss_limit_mb:
            errors.append(
                f"SmartLink RSS peaked at {max_rss_mb:.1f} MiB "
                f"(limit: {settings.rss_limit_mb} MiB)"
            )
    return errors