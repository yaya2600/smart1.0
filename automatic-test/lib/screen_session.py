"""lib/screen_session.py — 屏幕流黑盒会话的可复用启动 / 回连 / 清理夹具。

场景 37/38/39 各自维护了一份「bootstrap 建库 -> seed 非 legacy listener ->
带 CDP 正式启动 -> 拉起 Specter 回连 -> 动态桌面窗口」的编排；新增的 40
（30 分钟长跑）与 41（10 分钟 M1 损伤验收）需要完全相同的启动链路。这里把
这段编排收敛成一个 ``ScreenSession``，只调用 ``app_boot`` / ``agent_checkin``
/ ``kcp_download`` / ``screen_udp_probe`` 的既有 helper，不重写任何启动或
回连逻辑。

调用方负责创建 ``UdpRelay``（可预先配置损伤参数），启动后调用
``start_screen_stream`` 下发 2590，结束后调用 ``close``。
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

from . import ScenarioSkipped
from .agent_checkin import (
    build_callback_url,
    build_specter_command,
    resolve_specter_exe,
    tail_text,
    wait_for_agent_row,
    wait_for_established,
)
from .app_boot import (
    SINGLE_INSTANCE_PORT,
    count_established,
    database_path_for,
    find_new_log_files,
    inject_logging_block,
    parse_profile_listener_port,
    port_in_use,
    seed_listener_row,
    start_app,
    stop_process,
    wait_for_database,
    wait_for_log_line,
    wait_for_port_or_exit,
    wake_desktop,
    webview_debug_env,
)
from .kcp_download import (
    invoke_cdp_helper,
    new_agent_id_for_host,
    read_agent_ids_for_host,
    read_public_key_from_db,
    read_public_key_from_logs,
    resolve_cdp_runner,
)
from .screen_udp_probe import StatsProbe, UdpRelay, screen_payload
from .wait import ScenarioFailed

#: 复用 37 的等待参数：启动下限 / 日志宽限 / 落库下限 / CDP 与建链预算（秒）。
DEFAULT_MIN_BOOT_TIMEOUT_SECS = 60.0
DEFAULT_LOG_GRACE_SECS = 30.0
DEFAULT_MIN_AGENT_ROW_TIMEOUT_SECS = 5.0
DEFAULT_CDP_TIMEOUT_SECS = 120.0
DEFAULT_CDP_READY_TIMEOUT_SECS = 60.0
DEFAULT_CHANNEL_TIMEOUT_SECS = 30.0
DEFAULT_HELPER_WARMUP_SECS = 5.0
DEFAULT_FIRST_STATS_TIMEOUT_SECS = 12.0
#: 本机 Specter 的回连源地址。
DEFAULT_LOCAL_HOST = "127.0.0.1"
#: 正式启动 / 回连 / 建链日志行的固定文案。
BOOT_READY_LINE = "SmartLink 单进程核心已启动"
LISTENER_READY_LINE = "listener started"
SCREEN_CHANNEL_LINE = "screen udp channel established"
#: 清理残留 Specter 的超时（秒）。
_KILL_TIMEOUT_SECS = 15.0


@dataclass
class ScreenSessionSettings:
    """单个屏幕流会话的命名与超时参数；默认值与场景 37 保持一致。"""

    log_prefix: str
    log_dir_name: str = "logs"
    temp_profile_name: str = "profile.yaotl"
    seeded_listener_name: str = "default"
    local_host: str = DEFAULT_LOCAL_HOST
    cdp_port: int = 9333
    stub_remote_name: str = "screen-only.stub"
    bootstrap_log_prefix: str = ""
    app_stdout_name: str = "app-stdout.log"
    agent_stdout_name: str = "specter-stdout.log"
    bootstrap_stdout_name: str = "bootstrap-stdout.log"
    specter_image: str = "specter.exe"
    min_boot_timeout_secs: float = DEFAULT_MIN_BOOT_TIMEOUT_SECS
    log_grace_secs: float = DEFAULT_LOG_GRACE_SECS
    min_agent_row_timeout_secs: float = DEFAULT_MIN_AGENT_ROW_TIMEOUT_SECS
    cdp_timeout_secs: float = DEFAULT_CDP_TIMEOUT_SECS
    cdp_ready_timeout_secs: float = DEFAULT_CDP_READY_TIMEOUT_SECS
    channel_timeout_secs: float = DEFAULT_CHANNEL_TIMEOUT_SECS
    helper_warmup_secs: float = DEFAULT_HELPER_WARMUP_SECS
    start_dynamic_window: bool = True

    def __post_init__(self) -> None:
        if not self.bootstrap_log_prefix:
            # 不能以 log_prefix 开头：find_new_log_files 按前缀匹配，会把
            # bootstrap 日志误算进正式日志与 StatsProbe 扫描集合。
            self.bootstrap_log_prefix = f"boot-{self.log_prefix}"


def _specter_env() -> dict[str, str]:
    """干净环境 + 固定日志级别：脱掉 RUST_LOG 残留，保留 agent 调试行。"""
    env = dict(os.environ)
    env.pop("RUST_LOG", None)
    env["RUST_LOG"] = "specter=info,specter::agent=debug"
    return env


def _kill_stale_specter(image_name: str = "specter.exe") -> None:
    """清掉上一轮残留 Specter；单例互斥量会让新进程静默退出。"""
    try:
        subprocess.run(
            ["taskkill", "/F", "/IM", image_name],
            capture_output=True,
            text=True,
            timeout=_KILL_TIMEOUT_SECS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        pass


class ScreenSession:
    """一次已启动的 SmartLink + Specter 屏幕流会话及其清理句柄。"""

    def __init__(
        self,
        ctx,
        settings: ScreenSessionSettings,
        relay: UdpRelay,
        *,
        run_dir: Path,
        log_dir: Path,
        db_path: Path,
        temp_profile: Path,
        listener_port: int,
        cdp_runner: tuple[str, Path],
    ) -> None:
        self.ctx = ctx
        self.settings = settings
        self.relay = relay
        self.run_dir = run_dir
        self.log_dir = log_dir
        self.db_path = db_path
        self.temp_profile = temp_profile
        self.listener_port = listener_port
        self.node_exe, self.cdp_script = cdp_runner
        self.app_proc: subprocess.Popen | None = None
        self.agent_proc: subprocess.Popen | None = None
        self.helper_proc: subprocess.Popen | None = None
        self.agent_id: int | None = None
        self.demon_id: str = ""
        self.probe: StatsProbe | None = None
        #: 正式启动时刻（wall clock 秒），失败诊断与日志扫描都从这里开始。
        self.since: float = time.time()
        self._closed = False

    @property
    def app_stdout(self) -> Path:
        """SmartLink 正式启动的 stdout 日志路径。"""
        return self.run_dir / self.settings.app_stdout_name

    @property
    def agent_stdout(self) -> Path:
        """Specter stdout 日志路径。"""
        return self.run_dir / self.settings.agent_stdout_name

    @property
    def bootstrap_stdout(self) -> Path:
        """bootstrap 阶段 stdout 日志路径。"""
        return self.run_dir / self.settings.bootstrap_stdout_name

    @property
    def stub_remote_path(self) -> Path:
        """2590 下发时使用的占位远端路径。"""
        return self.run_dir / self.settings.stub_remote_name

    def start_screen_stream(self, relay_port: int | None = None, *, timeout: float | None = None) -> float:
        """通过 CDP 下发 2590 屏幕流命令并等待通道建立日志。"""
        if self.agent_id is None or self.probe is None:
            raise ScenarioFailed("屏幕会话尚未完成回连，无法下发 2590")
        port = int(relay_port if relay_port is not None else self.relay.local_port)
        start_since = time.time()
        invoke_cdp_helper(
            self.node_exe,
            self.cdp_script,
            agent_id=self.demon_id,
            remote_path=str(self.stub_remote_path),
            payload_b64=screen_payload(self.settings.local_host, port),
            cdp_port=self.settings.cdp_port,
            mode="start",
            timeout=timeout or self.settings.cdp_timeout_secs,
        )
        wait_for_log_line(
            self.log_dir,
            self.settings.log_prefix,
            SCREEN_CHANNEL_LINE,
            since=start_since,
            timeout=self.settings.channel_timeout_secs,
        )
        return start_since

    def wait_first_stats(self, timeout: float = DEFAULT_FIRST_STATS_TIMEOUT_SECS) -> dict:
        """等第一条 ``screen frame sink stats``；超时转 ScenarioFailed。"""
        if self.probe is None:
            raise ScenarioFailed("StatsProbe 未初始化")
        try:
            return self.probe.wait_first(timeout)
        except TimeoutError as exc:
            raise ScenarioFailed(f"屏幕流已建链但没出统计: {exc}") from exc

    def alive_guard(self) -> None:
        """两侧进程任一退出即抛 ScenarioFailed，避免采样空转。"""
        if self.app_proc is not None:
            exit_code = self.app_proc.poll()
            if exit_code is not None:
                raise ScenarioFailed(f"SmartLink 应用提前退出，退出码 {exit_code}")
        if self.agent_proc is not None:
            exit_code = self.agent_proc.poll()
            if exit_code is not None:
                raise ScenarioFailed(f"Specter 提前退出，退出码 {exit_code}")

    def failure_description(self, exc: object) -> str:
        """把异常与两侧现场拼成一条可复制的失败信息。"""
        lines = [
            str(exc),
            f"应用退出码: {self.app_proc.poll() if self.app_proc is not None else '未启动'}",
            f"Specter 退出码: {self.agent_proc.poll() if self.agent_proc is not None else '未启动'}",
            f"中继转发计数: agent->app={self.relay.forwarded_from_agent} "
            f"app->agent={self.relay.forwarded_to_agent}，注入丢包: "
            f"agent->app={self.relay.dropped_from_agent} app->agent={self.relay.dropped_to_agent}",
        ]
        if (agent_tail := tail_text(self.agent_stdout)):
            lines.extend(["--- Specter stdout 尾部 ---", agent_tail])
        app_logs = find_new_log_files(self.log_dir, self.settings.log_prefix, self.since)
        if app_logs and (app_tail := tail_text(app_logs[-1])):
            lines.extend([f"--- {app_logs[-1].name} 尾部 ---", app_tail])
        return "\n".join(lines)

    def close(self) -> None:
        """回收 helper / Specter / SmartLink 并关闭中继；可重复调用。"""
        if self._closed:
            return
        self._closed = True
        self.relay.close()
        if self.helper_proc is not None and self.helper_proc.poll() is None:
            self.helper_proc.terminate()
            try:
                self.helper_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.helper_proc.kill()
        if self.agent_proc is not None:
            try:
                stop_process(self.agent_proc)
            except Exception:  # noqa: BLE001 - 清理阶段不掩盖主异常
                pass
        if self.app_proc is not None:
            try:
                stop_process(
                    self.app_proc,
                    ports=(self.listener_port, SINGLE_INSTANCE_PORT),
                )
            except Exception:  # noqa: BLE001
                pass


def _check_prerequisites(ctx, settings: ScreenSessionSettings) -> tuple[Path, int, tuple[str, Path]]:
    """校验平台 / 运行上下文 / 端口 / 二进制，返回 run_dir、listener 端口、CDP 执行器。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("Specter 是 Windows 可执行文件，非 Windows 主机跳过")
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化")
    if port_in_use(SINGLE_INSTANCE_PORT):
        raise ScenarioSkipped(f"端口 {SINGLE_INSTANCE_PORT} 已被占用")
    available = (ctx.env.get("agents") or {}).get("available") or []
    if "specter" not in available:
        raise ScenarioSkipped("env.toml 的 [agents].available 未登记 specter")
    repo_root = Path(__file__).resolve().parent.parent.parent
    specter_exe = resolve_specter_exe(repo_root)
    if specter_exe is None:
        raise ScenarioSkipped("未找到 Specter 可执行文件")
    cdp_runner = resolve_cdp_runner()
    if cdp_runner is None:
        raise ScenarioSkipped("未找到 Python CDP 助手或 node，无法通过 CDP 下发命令")
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    return Path(ctx.run_dir), listener_port, cdp_runner


def launch_screen_session(
    ctx,
    *,
    settings: ScreenSessionSettings,
    relay: UdpRelay,
) -> ScreenSession:
    """按场景 37/38 的约定拉起 SmartLink + Specter，完成回连与动态桌面准备。"""
    run_dir, listener_port, cdp_runner = _check_prerequisites(ctx, settings)
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    log_dir = run_dir / settings.log_dir_name
    log_dir.mkdir(parents=True, exist_ok=True)
    temp_profile = run_dir / settings.temp_profile_name
    injected = inject_logging_block(
        source_text, str(log_dir), settings.log_prefix, log_format="Json"
    )
    temp_profile.write_text(injected, encoding="utf-8", newline="\n")
    db_path = database_path_for(run_dir)
    session = ScreenSession(
        ctx,
        settings,
        relay,
        run_dir=run_dir,
        log_dir=log_dir,
        db_path=db_path,
        temp_profile=temp_profile,
        listener_port=listener_port,
        cdp_runner=cdp_runner,
    )
    repo_root = Path(__file__).resolve().parent.parent.parent
    specter_exe = resolve_specter_exe(repo_root)
    assert specter_exe is not None  # _check_prerequisites 已校验
    powershell = shutil.which("powershell") or shutil.which("powershell.exe") or "powershell.exe"
    helper_script = Path(__file__).resolve().parent / "dxgi_dynamic_window.ps1"

    boot_timeout = max(
        float(getattr(ctx.timeouts, "listener_startup", 5.0)),
        settings.min_boot_timeout_secs,
    )
    database_timeout = boot_timeout + settings.log_grace_secs
    app_stdout, agent_stdout = session.app_stdout, session.agent_stdout
    bootstrap_stdout = session.bootstrap_stdout
    try:
        _kill_stale_specter(settings.specter_image)
        relay.start()
        # ---- 第一段：bootstrap 建库 ----
        bootstrap_since = time.time()
        with bootstrap_stdout.open("w", encoding="utf-8", newline="\n") as out:
            session.app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=out,
                extra_env={
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": settings.bootstrap_log_prefix,
                },
            )
            wait_for_log_line(
                log_dir,
                settings.bootstrap_log_prefix,
                BOOT_READY_LINE,
                since=bootstrap_since,
                timeout=database_timeout,
            )
            wait_for_database(run_dir, timeout=database_timeout)
        stop_process(session.app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))
        session.app_proc = None

        # ---- 第二段：seed 非 legacy listener，正式启动并打开 CDP ----
        seed_listener_row(
            db_path,
            name=settings.seeded_listener_name,
            bind_port=listener_port,
            callback_host=settings.local_host,
            legacy_mode=False,
        )
        session.since = time.time()
        with app_stdout.open("w", encoding="utf-8", newline="\n") as out:
            session.app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=out,
                extra_env={
                    **webview_debug_env(settings.cdp_port),
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": settings.log_prefix,
                },
            )
            wait_for_port_or_exit(
                session.app_proc, "127.0.0.1", listener_port, timeout=boot_timeout
            )
        wait_for_log_line(
            log_dir,
            settings.log_prefix,
            LISTENER_READY_LINE,
            since=session.since,
            timeout=boot_timeout + settings.log_grace_secs,
        )
        wait_for_port_or_exit(
            session.app_proc, "127.0.0.1", settings.cdp_port,
            timeout=settings.cdp_ready_timeout_secs,
        )

        public_key = read_public_key_from_logs(
            log_dir, settings.log_prefix, session.since, timeout=10.0
        ) or read_public_key_from_db(db_path, settings.seeded_listener_name)
        if not public_key:
            raise ScenarioFailed("日志与 ts_listener_keypairs 都没有取到 listener 公钥")

        known_agent_ids = set(read_agent_ids_for_host(db_path, settings.local_host))
        command = build_specter_command(
            specter_exe,
            build_callback_url(settings.local_host, listener_port),
            listener_pub_key=public_key,
        )
        with agent_stdout.open("w", encoding="utf-8", newline="\n") as agent_out:
            session.agent_proc = subprocess.Popen(
                command,
                cwd=str(run_dir),
                env=_specter_env(),
                stdout=agent_out,
                stderr=subprocess.STDOUT,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )

        def _guard() -> None:
            """采样前先看 agent 是否退出，避免空等满预算。"""
            exit_code = session.agent_proc.poll() if session.agent_proc is not None else None
            if exit_code is not None:
                raise ScenarioFailed(f"Specter 提前退出，退出码 {exit_code}")

        checkin_budget = float(ctx.timeouts.agent_checkin)
        deadline = time.monotonic() + checkin_budget
        wait_for_established(
            listener_port,
            timeout=checkin_budget,
            counter=lambda port: (_guard(), count_established(port))[1],
        )
        wait_for_agent_row(
            db_path,
            timeout=max(deadline - time.monotonic(), settings.min_agent_row_timeout_secs),
            counter=lambda path: (
                _guard(),
                len(set(read_agent_ids_for_host(path, settings.local_host)) - known_agent_ids),
            )[1],
        )
        agent_id = new_agent_id_for_host(db_path, settings.local_host, known_agent_ids)
        session.agent_id = agent_id
        session.demon_id = f"{agent_id:08X}"
        session.probe = StatsProbe(log_dir, settings.log_prefix, agent_id)

        if settings.start_dynamic_window:
            session.helper_proc = subprocess.Popen(
                [
                    powershell,
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    str(helper_script),
                ],
                cwd=str(run_dir),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            time.sleep(settings.helper_warmup_secs)
            wake_desktop()
        return session
    except ScenarioSkipped:
        session.close()
        raise
    except Exception as exc:
        description = session.failure_description(exc)
        session.close()
        raise ScenarioFailed(description) from exc
