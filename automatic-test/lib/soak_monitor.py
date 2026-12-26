"""lib/soak_monitor.py — 长跑衰老压测的参数、Windows 指标采样与 CSV。

本模块只放可单测的采样逻辑，不启动 SmartLink / Specter：

- ``SoakSettings`` 与 ``validate_soak_settings``：统一校验命令行 / 环境变量参数；
- ``ProcessMetrics`` 与 PowerShell 脚本构造 / JSON 解析：读取 RSS、私有内存、
  句柄数、GDI/USER 对象、CPU 累计时间；
- ``select_target_pid``：多实例时按启动时间选最新进程，显式 PID 优先；
- ``sample_sqlite_bytes``：主库 + ``-wal`` + ``-shm`` 体积；
- ``SoakSample`` 与 CSV 读写：采样行结构固定，方便长跑中边跑边写。

Windows 采样只依赖系统自带 PowerShell 与 user32!GetGuiResources，不引入第三方库。
"""

from __future__ import annotations

import csv
import json
import math
import os
import shutil
import subprocess
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Iterable

from .app_boot import find_new_log_files

#: 长跑默认参数：30 分钟、1 分钟采样一次、每 5 分钟断链 10 秒/开关一次视图。
DEFAULT_SOAK_DURATION_MINUTES = 30.0
DEFAULT_SAMPLE_INTERVAL_MINUTES = 1.0
DEFAULT_DISCONNECT_MINUTES = 5.0
DEFAULT_DISCONNECT_SECONDS = 10.0
DEFAULT_VIEW_TOGGLE_MINUTES = 5.0
DEFAULT_VIEW_CLOSED_SECONDS = 8.0
DEFAULT_MIN_FPS = 5.0
DEFAULT_IMAGE_NAME = "SmartLink.exe"

#: 断链时长上限（秒）：必须明显小于 keepalive 判死阈值 30 秒
#: （common/src/screen/keepalive.rs:25-38），否则测到的是 PeerDead 而不是恢复。
MAX_DISCONNECT_SECONDS = 25.0
#: 视图关闭时长上限（秒）：小于 agent 侧 30 秒管线保温窗口，重开可直接复用管线。
MAX_VIEW_CLOSED_SECONDS = 25.0

#: 单次 PowerShell 采样子进程超时（秒）。冷启动 Add-Type 约数百毫秒。
_PS_TIMEOUT_SECS = 15.0
#: Windows PowerShell 可执行文件名候选。
_POWERSHELL_CANDIDATES = ("powershell", "powershell.exe")

#: 环境变量前缀：soak_test.py / 场景 40 共用；单测可传自定义 prefix。
SOAK_ENV_PREFIX = "SMARTLINK_SOAK_"

#: CSV 列顺序固定，报告与复盘脚本都依赖这个顺序。
CSV_COLUMNS: tuple[str, ...] = (
    "sample_index",
    "elapsed_seconds",
    "wall_time",
    "phase",
    "pid",
    "rss_mb",
    "private_mb",
    "handles",
    "gdi_objects",
    "user_objects",
    "sqlite_bytes",
    "sqlite_wal_bytes",
    "fps",
    "stored",
    "malformed",
    "peer_dead",
    "note",
)


@dataclass
class SoakSettings:
    """长跑压测运行参数（命令行 / 环境变量解析后的统一形态）。"""

    duration_minutes: float = DEFAULT_SOAK_DURATION_MINUTES
    sample_interval_minutes: float = DEFAULT_SAMPLE_INTERVAL_MINUTES
    disconnect_minutes: float = DEFAULT_DISCONNECT_MINUTES
    disconnect_seconds: float = DEFAULT_DISCONNECT_SECONDS
    view_toggle_minutes: float = DEFAULT_VIEW_TOGGLE_MINUTES
    view_closed_seconds: float = DEFAULT_VIEW_CLOSED_SECONDS
    min_fps: float = DEFAULT_MIN_FPS
    out_dir: str | None = None


def validate_soak_settings(settings: SoakSettings) -> None:
    """校验长跑参数；非法时抛 ``ValueError`` 并说明具体字段。"""
    if not math.isfinite(settings.duration_minutes) or settings.duration_minutes <= 0:
        raise ValueError("--duration-minutes 必须是大于 0 的有限数")
    if (
        not math.isfinite(settings.sample_interval_minutes)
        or settings.sample_interval_minutes <= 0
    ):
        raise ValueError("--sample-interval-minutes 必须是大于 0 的有限数")
    if not math.isfinite(settings.disconnect_minutes) or settings.disconnect_minutes < 0:
        raise ValueError("--disconnect-minutes 不能为负（0 表示关闭断链周期）")
    if settings.disconnect_minutes > 0:
        if not math.isfinite(settings.disconnect_seconds) or settings.disconnect_seconds <= 0:
            raise ValueError("--disconnect-seconds 必须大于 0")
        if settings.disconnect_seconds > MAX_DISCONNECT_SECONDS:
            raise ValueError(
                f"--disconnect-seconds 不能超过 {MAX_DISCONNECT_SECONDS:.0f} 秒"
                "（keepalive 判死阈值 30 秒，超时会把断链测成 PeerDead）"
            )
    if not math.isfinite(settings.view_toggle_minutes) or settings.view_toggle_minutes < 0:
        raise ValueError("--view-toggle-minutes 不能为负（0 表示关闭视图开关周期）")
    if settings.view_toggle_minutes > 0:
        if not math.isfinite(settings.view_closed_seconds) or settings.view_closed_seconds < 0:
            raise ValueError("--view-closed-seconds 不能为负")
        if settings.view_closed_seconds > MAX_VIEW_CLOSED_SECONDS:
            raise ValueError(
                f"--view-closed-seconds 不能超过 {MAX_VIEW_CLOSED_SECONDS:.0f} 秒"
                "（应小于 30 秒管线保温窗口）"
            )
    if not math.isfinite(settings.min_fps) or settings.min_fps < 0:
        raise ValueError("--min-fps 不能为负")


def _env_float(env: dict[str, str], key: str, default: float) -> float:
    """读取一个浮点环境变量；空串按默认值处理，非法文本抛 ValueError。"""
    raw = env.get(key)
    if raw is None or str(raw).strip() == "":
        return default
    try:
        return float(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"环境变量 {key} 不是合法数字: {raw!r}") from exc


def settings_from_env(
    environ: dict[str, str] | None = None,
    *,
    prefix: str = SOAK_ENV_PREFIX,
) -> SoakSettings:
    """从环境变量构造并校验 ``SoakSettings``（场景 40 / CLI 共用）。"""
    env = os.environ if environ is None else environ
    settings = SoakSettings(
        duration_minutes=_env_float(env, prefix + "DURATION_MINUTES", DEFAULT_SOAK_DURATION_MINUTES),
        sample_interval_minutes=_env_float(
            env, prefix + "SAMPLE_INTERVAL_MINUTES", DEFAULT_SAMPLE_INTERVAL_MINUTES
        ),
        disconnect_minutes=_env_float(
            env, prefix + "DISCONNECT_MINUTES", DEFAULT_DISCONNECT_MINUTES
        ),
        disconnect_seconds=_env_float(
            env, prefix + "DISCONNECT_SECONDS", DEFAULT_DISCONNECT_SECONDS
        ),
        view_toggle_minutes=_env_float(
            env, prefix + "VIEW_TOGGLE_MINUTES", DEFAULT_VIEW_TOGGLE_MINUTES
        ),
        view_closed_seconds=_env_float(
            env, prefix + "VIEW_CLOSED_SECONDS", DEFAULT_VIEW_CLOSED_SECONDS
        ),
        min_fps=_env_float(env, prefix + "MIN_FPS", DEFAULT_MIN_FPS),
        out_dir=(env.get(prefix + "OUT") or "").strip() or None,
    )
    validate_soak_settings(settings)
    return settings


def settings_to_env(settings: SoakSettings) -> dict[str, str]:
    """把 ``SoakSettings`` 序列化回环境变量，供 CLI 子进程透传。"""
    env = {
        SOAK_ENV_PREFIX + "DURATION_MINUTES": repr(settings.duration_minutes),
        SOAK_ENV_PREFIX + "SAMPLE_INTERVAL_MINUTES": repr(settings.sample_interval_minutes),
        SOAK_ENV_PREFIX + "DISCONNECT_MINUTES": repr(settings.disconnect_minutes),
        SOAK_ENV_PREFIX + "DISCONNECT_SECONDS": repr(settings.disconnect_seconds),
        SOAK_ENV_PREFIX + "VIEW_TOGGLE_MINUTES": repr(settings.view_toggle_minutes),
        SOAK_ENV_PREFIX + "VIEW_CLOSED_SECONDS": repr(settings.view_closed_seconds),
        SOAK_ENV_PREFIX + "MIN_FPS": repr(settings.min_fps),
    }
    if settings.out_dir:
        env[SOAK_ENV_PREFIX + "OUT"] = str(settings.out_dir)
    return env


@dataclass(frozen=True)
class ProcessMetrics:
    """一次进程资源采样的原始值（字节 / 计数均为整数）。"""

    pid: int
    rss_bytes: int | None = None
    private_bytes: int | None = None
    handles: int | None = None
    gdi_objects: int | None = None
    user_objects: int | None = None
    cpu_seconds: float | None = None
    start_time_utc: str = ""


@dataclass
class SoakSample:
    """一个长跑采样点；缺失指标用 ``None`` 表示，CSV 中落为空字段。"""

    sample_index: int
    elapsed_seconds: float
    wall_time: str
    phase: str = "steady"
    pid: int | None = None
    rss_mb: float | None = None
    private_mb: float | None = None
    handles: int | None = None
    gdi_objects: int | None = None
    user_objects: int | None = None
    sqlite_bytes: int | None = None
    sqlite_wal_bytes: int | None = None
    fps: float | None = None
    stored: int | None = None
    malformed: int | None = None
    peer_dead: int | None = None
    note: str = ""

    def to_dict(self) -> dict[str, Any]:
        """转成可 JSON 序列化的字典。"""
        return asdict(self)

    def to_csv_row(self) -> dict[str, str]:
        """转成固定列的 CSV 行；None 写空串。"""
        values = asdict(self)
        row: dict[str, str] = {}
        for key in CSV_COLUMNS:
            value = values.get(key)
            if value is None:
                row[key] = ""
            elif isinstance(value, float):
                row[key] = f"{value:.3f}"
            else:
                row[key] = str(value)
        return row

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "SoakSample":
        """从 JSON / CSV 字典还原采样点；缺列或空值按 None 处理。"""
        return cls(
            sample_index=int(data.get("sample_index") or 0),
            elapsed_seconds=float(data.get("elapsed_seconds") or 0.0),
            wall_time=str(data.get("wall_time") or ""),
            phase=str(data.get("phase") or "steady"),
            pid=_optional_int(data.get("pid")),
            rss_mb=_optional_float(data.get("rss_mb")),
            private_mb=_optional_float(data.get("private_mb")),
            handles=_optional_int(data.get("handles")),
            gdi_objects=_optional_int(data.get("gdi_objects")),
            user_objects=_optional_int(data.get("user_objects")),
            sqlite_bytes=_optional_int(data.get("sqlite_bytes")),
            sqlite_wal_bytes=_optional_int(data.get("sqlite_wal_bytes")),
            fps=_optional_float(data.get("fps")),
            stored=_optional_int(data.get("stored")),
            malformed=_optional_int(data.get("malformed")),
            peer_dead=_optional_int(data.get("peer_dead")),
            note=str(data.get("note") or ""),
        )


def _optional_int(value: Any) -> int | None:
    """把 JSON / CSV 值转成 int；空值或非法值返回 None。"""
    if value is None or value == "" or isinstance(value, bool):
        return None
    try:
        return int(float(value))
    except (TypeError, ValueError):
        return None


def _optional_float(value: Any) -> float | None:
    """把 JSON / CSV 值转成 float；空值或非法值返回 None。"""
    if value is None or value == "" or isinstance(value, bool):
        return None
    try:
        parsed = float(value)
    except (TypeError, ValueError):
        return None
    return parsed if math.isfinite(parsed) else None


def _is_windows() -> bool:
    """当前解释器是否在 Windows 上（单测可打补丁替换）。"""
    return os.name == "nt"


def _powershell_exe() -> str:
    """找到可用的 powershell 可执行文件，找不到时返回默认名让子进程报错。"""
    for candidate in _POWERSHELL_CANDIDATES:
        found = shutil.which(candidate)
        if found:
            return found
    return _POWERSHELL_CANDIDATES[0]


def _process_name(image_name: str) -> str:
    """Get-Process 的 ProcessName 不带 .exe 后缀。"""
    name = image_name.strip()
    if name.lower().endswith(".exe"):
        name = name[:-4]
    return name or "SmartLink"


def _ps_single_quote(text: str) -> str:
    """PowerShell 单引号字符串转义：单引号翻倍。"""
    return text.replace("'", "''")


def build_discover_processes_script(image_name: str = DEFAULT_IMAGE_NAME) -> str:
    """构造列出同名进程及其启动时间的 PowerShell 脚本（输出 JSON）。"""
    name = _ps_single_quote(_process_name(image_name))
    return (
        "$ErrorActionPreference='SilentlyContinue';"
        f"$name='{name}';"
        "$procs=@(Get-Process -ErrorAction SilentlyContinue | "
        "Where-Object { $_.ProcessName -ieq $name });"
        "$list=@(foreach($p in $procs){"
        "$s='';"
        "try{$s=$p.StartTime.ToUniversalTime().ToString('o')}catch{};"
        "[ordered]@{pid=[int]$p.Id;start_time_utc=$s}"
        "});"
        "$list | ConvertTo-Json -Compress -InputObject $list"
    )


def parse_process_list(text: str) -> list[dict[str, Any]]:
    """解析进程发现脚本输出，兼容单对象 / 数组 / 空输出。"""
    stripped = (text or "").strip().lstrip("\ufeff")
    if not stripped:
        return []
    try:
        payload = json.loads(stripped)
    except json.JSONDecodeError:
        return []
    if isinstance(payload, dict):
        payload = [payload]
    if not isinstance(payload, list):
        return []
    result: list[dict[str, Any]] = []
    for item in payload:
        if not isinstance(item, dict):
            continue
        pid = _optional_int(item.get("pid"))
        if pid is None or pid <= 0:
            continue
        result.append(
            {
                "pid": pid,
                "start_time_utc": str(item.get("start_time_utc") or ""),
            }
        )
    return result


def select_target_pid(
    processes: Iterable[dict[str, Any]],
    *,
    preferred_pid: int | None = None,
    exclude_pids: Iterable[int] = (),
) -> int | None:
    """选择要采样的 PID：显式 PID 优先，否则取启动时间最新的同名进程。

    ``preferred_pid`` 在候选里找不到时返回 ``None``，不会退而采到残留的旧实例；
    只有当候选列表为空时才直接信任显式 PID（调用方刚拉起、查询失败场景）。
    """
    excluded = {int(pid) for pid in exclude_pids}
    candidates = [
        item for item in processes if int(item["pid"]) not in excluded
    ]
    if preferred_pid is not None:
        preferred = int(preferred_pid)
        if preferred in excluded:
            return None
        if any(int(item["pid"]) == preferred for item in candidates):
            return preferred
        return preferred if not candidates else None
    if not candidates:
        return None
    newest = max(
        candidates,
        key=lambda item: (str(item.get("start_time_utc") or ""), int(item["pid"])),
    )
    return int(newest["pid"])


def _parse_tasklist_pids(text: str, image_name: str) -> list[dict[str, Any]]:
    """tasklist CSV 回退：解析所有同名 PID（无启动时间，按输出顺序）。"""
    target = image_name.strip().lower()
    found: list[dict[str, Any]] = []
    for raw in text.splitlines():
        line = raw.strip()
        if not line.startswith('"'):
            continue
        try:
            row = next(csv.reader([line]))
        except (csv.Error, StopIteration):
            continue
        if len(row) < 2 or row[0].strip().lower() != target:
            continue
        pid = _optional_int(row[1])
        if pid is not None and pid > 0:
            found.append({"pid": pid, "start_time_utc": ""})
    return found


def discover_processes(
    image_name: str = DEFAULT_IMAGE_NAME,
    *,
    timeout: float = _PS_TIMEOUT_SECS,
) -> list[dict[str, Any]]:
    """列出本机同名进程（Windows 走 PowerShell，失败回退 tasklist）。"""
    if _is_windows():
        try:
            completed = subprocess.run(
                [
                    _powershell_exe(),
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    build_discover_processes_script(image_name),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout,
            )
            if completed.returncode == 0:
                parsed = parse_process_list(completed.stdout)
                if parsed:
                    return parsed
        except (OSError, subprocess.TimeoutExpired):
            pass
        try:
            completed = subprocess.run(
                ["tasklist", "/FI", f"IMAGENAME eq {image_name}", "/FO", "CSV", "/NH"],
                capture_output=True,
                text=True,
                encoding="mbcs",
                errors="replace",
                timeout=timeout,
            )
            if completed.returncode == 0:
                return _parse_tasklist_pids(completed.stdout, image_name)
        except (OSError, subprocess.TimeoutExpired):
            return []
        return []
    # POSIX：pgrep 不可用时返回空，由调用方按显式 PID 采样。
    try:
        completed = subprocess.run(
            ["pgrep", "-x", _process_name(image_name)],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired):
        return []
    if completed.returncode != 0:
        return []
    return [
        {"pid": int(line.strip()), "start_time_utc": ""}
        for line in completed.stdout.splitlines()
        if line.strip().isdigit()
    ]


def build_sample_script(pid: int) -> str:
    """构造按 PID 读取 RSS / 句柄 / GDI / USER 的 PowerShell 脚本（输出 JSON）。"""
    pid_value = int(pid)
    return (
        "$ErrorActionPreference='SilentlyContinue';"
        "try{"
        "Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; "
        "public static class GuiResProbe { [DllImport(\"user32.dll\")] "
        "public static extern uint GetGuiResources(IntPtr hProcess, uint uiFlags); }' "
        "-ErrorAction SilentlyContinue"
        "}catch{};"
        f"$p=Get-Process -Id {pid_value} -ErrorAction Stop;"
        "$gdi=-1;$user=-1;"
        "try{$gdi=[int][GuiResProbe]::GetGuiResources($p.Handle,0);"
        "$user=[int][GuiResProbe]::GetGuiResources($p.Handle,1)}catch{};"
        "$start='';"
        "try{$start=$p.StartTime.ToUniversalTime().ToString('o')}catch{};"
        "$cpu=$null;try{$cpu=[double]$p.CPU}catch{};"
        "$o=[ordered]@{pid=[int]$p.Id;rss_bytes=[int64]$p.WorkingSet64;"
        "private_bytes=[int64]$p.PrivateMemorySize64;handles=[int]$p.HandleCount;"
        "gdi_objects=$gdi;user_objects=$user;cpu_seconds=$cpu;start_time_utc=$start};"
        "$o | ConvertTo-Json -Compress"
    )


def parse_process_metrics(text: str) -> ProcessMetrics | None:
    """解析进程采样脚本的 JSON 输出；解析失败返回 None。"""
    stripped = (text or "").strip().lstrip("\ufeff")
    if not stripped:
        return None
    payload: Any = None
    try:
        payload = json.loads(stripped)
    except json.JSONDecodeError:
        for line in reversed(stripped.splitlines()):
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                payload = json.loads(line)
                break
            except json.JSONDecodeError:
                continue
    if isinstance(payload, list) and payload:
        payload = payload[-1]
    if not isinstance(payload, dict):
        return None
    pid = _optional_int(payload.get("pid"))
    if pid is None or pid <= 0:
        return None
    return ProcessMetrics(
        pid=pid,
        rss_bytes=_non_negative_int(payload.get("rss_bytes")),
        private_bytes=_non_negative_int(payload.get("private_bytes")),
        handles=_non_negative_int(payload.get("handles")),
        gdi_objects=_non_negative_int(payload.get("gdi_objects")),
        user_objects=_non_negative_int(payload.get("user_objects")),
        cpu_seconds=_optional_float(payload.get("cpu_seconds")),
        start_time_utc=str(payload.get("start_time_utc") or ""),
    )


def _non_negative_int(value: Any) -> int | None:
    """解析非负整数；脚本里 -1 表示 GetGuiResources 调用失败，按 None 处理。"""
    parsed = _optional_int(value)
    return parsed if parsed is not None and parsed >= 0 else None


def sample_process_metrics(
    pid: int | None,
    *,
    image_name: str = DEFAULT_IMAGE_NAME,
    exclude_pids: Iterable[int] = (),
    timeout: float = _PS_TIMEOUT_SECS,
) -> ProcessMetrics | None:
    """采样本机进程指标；失败返回 None，不抛异常。

    ``pid`` 为空时按映像名发现进程并选最新启动的实例（排除 ``exclude_pids``）；
    ``pid`` 明确时只采该 PID，避免进程重启或残留实例导致采到错误对象。
    """
    target_pid = pid
    if target_pid is None:
        processes = discover_processes(image_name, timeout=timeout)
        target_pid = select_target_pid(processes, exclude_pids=exclude_pids)
    if target_pid is None or int(target_pid) <= 0:
        return None
    target_pid = int(target_pid)

    if _is_windows():
        try:
            completed = subprocess.run(
                [
                    _powershell_exe(),
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    build_sample_script(target_pid),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout,
            )
        except (OSError, subprocess.TimeoutExpired):
            return None
        if completed.returncode != 0:
            return None
        return parse_process_metrics(completed.stdout)

    # 非 Windows 兜底：ps 读 RSS，/proc 读句柄数；GDI/USER 无对应概念。
    try:
        completed = subprocess.run(
            ["ps", "-p", str(target_pid), "-o", "rss="],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    rss_kb = _optional_int(completed.stdout.strip().splitlines()[0] if completed.stdout.strip() else "")
    if rss_kb is None:
        return None
    fd_dir = Path(f"/proc/{target_pid}/fd")
    handles: int | None = None
    if fd_dir.is_dir():
        try:
            handles = len(list(fd_dir.iterdir()))
        except OSError:
            handles = None
    return ProcessMetrics(
        pid=target_pid,
        rss_bytes=rss_kb * 1024,
        handles=handles,
    )


def sample_sqlite_bytes(db_path: str | Path) -> tuple[int | None, int | None]:
    """返回 ``(主库+WAL+SHM 总字节, WAL 字节)``；数据库不存在返回 ``(None, None)``。"""
    path = Path(db_path)
    if not path.is_file():
        return None, None
    try:
        main_size = path.stat().st_size
    except OSError:
        return None, None
    wal_size = 0
    shm_size = 0
    for suffix, is_wal in (("-wal", True), ("-shm", False)):
        sidecar = Path(str(path) + suffix)
        try:
            size = sidecar.stat().st_size
        except OSError:
            size = 0
        if is_wal:
            wal_size = size
        else:
            shm_size = size
    return main_size + wal_size + shm_size, wal_size


def local_now_iso() -> str:
    """本地时间 ISO8601 字符串（含时区偏移），用于报告与事件时间线。"""
    return time.strftime("%Y-%m-%dT%H:%M:%S%z")


def collect_host_sample(
    *,
    sample_index: int,
    elapsed_seconds: float,
    phase: str = "steady",
    pid: int | None = None,
    db_path: str | Path | None = None,
    image_name: str = DEFAULT_IMAGE_NAME,
    note: str = "",
) -> SoakSample:
    """采一次进程 + SQLite 资源；进程采样失败时字段留空并在备注说明。"""
    metrics = sample_process_metrics(pid, image_name=image_name)
    sqlite_bytes, wal_bytes = (
        sample_sqlite_bytes(db_path) if db_path is not None else (None, None)
    )
    notes: list[str] = []
    if note:
        notes.append(note)
    if metrics is None:
        notes.append("进程采样失败")
    return SoakSample(
        sample_index=sample_index,
        elapsed_seconds=round(elapsed_seconds, 3),
        wall_time=local_now_iso(),
        phase=phase,
        pid=metrics.pid if metrics is not None else pid,
        rss_mb=(
            round(metrics.rss_bytes / (1024 * 1024), 3)
            if metrics is not None and metrics.rss_bytes is not None
            else None
        ),
        private_mb=(
            round(metrics.private_bytes / (1024 * 1024), 3)
            if metrics is not None and metrics.private_bytes is not None
            else None
        ),
        handles=metrics.handles if metrics is not None else None,
        gdi_objects=metrics.gdi_objects if metrics is not None else None,
        user_objects=metrics.user_objects if metrics is not None else None,
        sqlite_bytes=sqlite_bytes,
        sqlite_wal_bytes=wal_bytes,
        note="; ".join(notes),
    )


def count_log_occurrences(
    log_dir: str | Path,
    prefix: str,
    since: float,
    needle: str,
) -> int:
    """统计本轮日志里包含 ``needle`` 的行数（用于 PeerDead 等事件计数）。"""
    total = 0
    for path in find_new_log_files(log_dir, prefix, since):
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        total += sum(1 for line in text.splitlines() if needle in line)
    return total


def _atomic_write_text(path: Path, text: str) -> None:
    """原子写文本文件：同目录临时文件写完后替换。"""
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(text, encoding="utf-8", newline="")
    temporary.replace(path)


def write_samples_csv(path: str | Path, samples: Iterable[SoakSample | dict[str, Any]]) -> Path:
    """把采样序列整表写入 CSV（原子替换）。"""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    temporary = target.with_name(target.name + ".tmp")
    with temporary.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=list(CSV_COLUMNS))
        writer.writeheader()
        for sample in samples:
            item = sample if isinstance(sample, SoakSample) else SoakSample.from_dict(sample)
            writer.writerow(item.to_csv_row())
    temporary.replace(target)
    return target


def append_sample_csv(path: str | Path, sample: SoakSample) -> Path:
    """追加一行采样到 CSV；文件不存在时先写表头（长跑中边跑边落盘）。"""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    need_header = not target.is_file() or target.stat().st_size == 0
    with target.open("a", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=list(CSV_COLUMNS))
        if need_header:
            writer.writeheader()
        writer.writerow(sample.to_csv_row())
    return target


def read_samples_csv(path: str | Path) -> list[SoakSample]:
    """读回 CSV 采样行，供报告解析 / 单测使用。"""
    target = Path(path)
    samples: list[SoakSample] = []
    with target.open("r", encoding="utf-8", newline="") as handle:
        for row in csv.DictReader(handle):
            samples.append(SoakSample.from_dict(dict(row)))
    return samples


def new_run_dir(prefix: str, *, root: str | Path | None = None) -> Path:
    """在 ``automatic-test/runs/`` 下生成带时间戳且不冲突的结果目录。"""
    base = (
        Path(root)
        if root is not None
        else Path(__file__).resolve().parent.parent / "runs"
    )
    base.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    candidate = base / f"{prefix}-{stamp}"
    index = 1
    while candidate.exists():
        candidate = base / f"{prefix}-{stamp}-{index}"
        index += 1
    return candidate


def settings_dict(settings: SoakSettings) -> dict[str, Any]:
    """``SoakSettings`` 转 JSON 字典（报告运行信息用）。"""
    return asdict(settings)
