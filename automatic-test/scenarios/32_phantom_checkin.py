"""场景 32：Phantom（Linux 靶机）回连与 checkin。

本机起临时 profile 的 listener，SSH 到靶机拉起 Phantom，等 ESTABLISHED，
再等 ts_agents 落行。ESTABLISHED 只证明 TCP 通了，落库才证明整条
DEMON_INIT 被解析并建档。

跳过：非 Windows / 无 exe 或 run_dir / 50199 被占 / 无 Linux 靶机 /
agents.available 无 phantom / SSH 不通 / 靶机无 phantom。
失败：应用退出、listener 日志超时、靶机连不到回调口、90 秒无 ESTABLISHED、
ts_agents 不增行、远端 Phantom 提前退出。
通过：ESTABLISHED >= 1 且 ts_agents >= 1。

回调地址不用 env 的 callback_host（那是公网中转），改用 UDP connect 借
路由表选面朝靶机的本机地址。临时 profile 必须注入 LegacyMode：Phantom
走 Demon 兼容头 size|magic|agent_id，否则 checkin 必然 404。
"""

from __future__ import annotations

import re
import socket
import sys
import time
from dataclasses import replace
from pathlib import Path

from lib import ScenarioSkipped
from lib.agent_checkin import (
    build_callback_url,
    count_agents_in_sqlite,
    tail_text,
    wait_for_agent_row,
    wait_for_established,
)
from lib.app_boot import (
    SINGLE_INSTANCE_PORT,
    bootstrap_database,
    count_established,
    database_path_for,
    find_new_log_files,
    inject_listener_legacy_mode,
    inject_logging_block,
    parse_profile_listener_port,
    port_in_use,
    seed_listener_row,
    start_app,
    stop_process,
    wait_for_log_line,
    wait_for_port_or_exit,
)
from lib.app_resource_monitor import (
    AppResourceMonitor,
    assert_resource_limits,
    format_samples_for_output,
    load_app_monitor_settings,
)
from lib.deploy import DeployError, kill_linux_process_by_pid, preflight_ssh, run_remote
from lib.phantom_remote import build_phantom_start_command
from lib.wait import ScenarioFailed

DESCRIPTION = "Phantom（Linux 靶机）回连与 checkin"
WINDOWS_REQUIRED = True

#: 靶机上 Phantom 的绝对路径；场景只验证，不负责构建。
_PHANTOM_BIN = "/root/smartlink-src/target/release/phantom"
#: 靶机侧工作目录与 stdout 落盘位置。
_REMOTE_DIR = "/tmp/rc-test"
_REMOTE_LOG = f"{_REMOTE_DIR}/phantom-stdout.log"
#: 远端启动命令回显的 PID 标记与入站预检标记。
_PID_MARKER = "RCTEST_PHANTOM_PID:"
_OPEN_MARKER = "RCTEST_OPEN"

#: 启动等待下限（秒）：Tauri 壳冷启动 + listener 初始化。
_MIN_BOOT_TIMEOUT_SECS = 60.0
#: 端口就绪后再等 listener 日志的额外预算（秒）。
_LOG_GRACE_SECS = 30.0
#: ESTABLISHED 命中后留给 ts_agents 落库的最短预算（秒）。
_MIN_AGENT_ROW_TIMEOUT_SECS = 5.0
#: 远端探活最小间隔（秒）；每次探活都是一次 SSH，不能太密。
_LIVENESS_PROBE_SECS = 5.0
#: 远端 kill / 诊断命令超时（秒）。
_REMOTE_CMD_TIMEOUT_SECS = 15

#: 清理靶机残留 Phantom 的 pkill 模式。写成 [p]hantom 是为了不匹配模式
#: 自身：SSH 远程命令的命令行也含这串字面量，普通写法会杀掉 pkill 的 shell。
_STALE_PATTERN = "target/release/[p]hantom"

#: 临时 profile 与本地产物文件名。
_TEMP_PROFILE_NAME = "profile.yaotl"
_LOG_DIR_NAME = "logs"
_LOG_PREFIX = "master-phantom"
_APP_STDOUT_NAME = "app-stdout.log"
_BOOTSTRAP_STDOUT_NAME = "app-bootstrap.log"
_BOOTSTRAP_LOG_PREFIX = "master-bootstrap"
#: 预写 listener 名称与场景 30 保持一致，共用 run 目录时覆盖同一行。
_SEEDED_LISTENER_NAME = "default"

#: listener 就绪日志行（edge/src/listeners/manager/lifecycle.rs）。
_LISTENER_READY_LINE = "listener started"

#: 拉起 Phantom 的睡眠参数：1 秒基础间隔、0 抖动。
_SLEEP_DELAY_MS = 1000
_SLEEP_JITTER = 0


def _detect_local_ip(remote_host: str) -> str | None:
    """探测面朝靶机的本机地址。

    UDP connect 只让内核按路由表选源地址，不发包；比枚举网卡更可靠。
    """
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
            probe.settimeout(2.0)
            probe.connect((remote_host, 22))
            return probe.getsockname()[0]
    except OSError:
        return None


def _remote_alive(target, pid: int) -> bool:
    """看远端 Phantom 是否还活着。

    if/echo 让命令自身永远返回 0，避免 DeployError 与“进程已死”混淆；
    SSH 抖动时按存活处理，让主超时给出更完整的现场。
    """
    command = (
        f"if kill -0 {pid} 2>/dev/null; then echo RCTEST_ALIVE; "
        "else echo RCTEST_DEAD; fi"
    )
    try:
        output = run_remote(target, command, timeout=_REMOTE_CMD_TIMEOUT_SECS)
    except DeployError:
        return True
    return "RCTEST_DEAD" not in output


def _kill_stale_remote_phantom(target) -> None:
    """best-effort 清掉靶机残留 Phantom，避免旧会话干扰本轮计数。"""
    try:
        run_remote(
            target,
            f"pkill -9 -f '{_STALE_PATTERN}' 2>/dev/null || true",
            timeout=_REMOTE_CMD_TIMEOUT_SECS,
        )
    except DeployError as exc:
        print(f"  [warn] 清理靶机残留 Phantom 失败（忽略）: {exc}")


def _fetch_remote_tail(target) -> str:
    """取远端 stdout 尾部；SSH 已断时返回空串，诊断不能再抛错。"""
    try:
        return run_remote(
            target,
            f"tail -n 80 {_REMOTE_LOG} 2>/dev/null || true",
            timeout=_REMOTE_CMD_TIMEOUT_SECS,
        )
    except DeployError:
        return ""


def _describe_failure(
    exc: Exception,
    *,
    target,
    remote_pid: int | None,
    remote_tail: str,
    log_dir: Path,
    since: float,
    app_proc,
) -> str:
    """把异常、远端存活状态与两侧日志拼成可复制的失败信息。"""
    app_exit = app_proc.poll() if app_proc is not None else "未启动"
    if remote_pid is None:
        remote_state = "未拉起"
    else:
        remote_state = "存活" if _remote_alive(target, remote_pid) else "已退出"
    lines = [str(exc), f"应用退出码: {app_exit}",
             f"靶机 Phantom: PID {remote_pid}（{remote_state}）"]
    if remote_tail:
        lines += ["--- 靶机 Phantom stdout 尾部 ---", remote_tail]
    try:
        app_logs = find_new_log_files(log_dir, _LOG_PREFIX, since)
    except OSError:
        app_logs = []
    if app_logs:
        app_tail = tail_text(app_logs[-1])
        if app_tail:
            lines += [f"--- {app_logs[-1].name} 尾部 ---", app_tail]
    return "\n".join(lines)


def run(ctx) -> None:
    """启动本机 listener，在靶机拉起 Phantom，验证回连与建档。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("本场景要求 master 跑在 Windows 本机，非 Windows 跳过")
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile，跳过回连场景")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化，跳过回连场景")
    if ctx.linux is None:
        raise ScenarioSkipped("未配置 Linux 靶机（targets.toml），跳过 Phantom 场景")
    if port_in_use(SINGLE_INSTANCE_PORT):
        raise ScenarioSkipped(
            f"端口 {SINGLE_INSTANCE_PORT} 已被占用，可能已有 SmartLink 实例在运行"
        )
    available = (ctx.env.get("agents") or {}).get("available") or []
    if "phantom" not in available:
        raise ScenarioSkipped("env.toml 的 [agents].available 未登记 phantom，跳过")

    target = ctx.linux
    try:
        preflight_ssh(target)
    except DeployError as exc:
        raise ScenarioSkipped(f"靶机 {target.host} SSH 不可用: {exc}") from exc
    probe = run_remote(
        target,
        f"test -x {_PHANTOM_BIN} && echo RCTEST_BIN_OK || echo RCTEST_BIN_MISSING",
        timeout=_REMOTE_CMD_TIMEOUT_SECS,
    )
    if "RCTEST_BIN_OK" not in probe:
        raise ScenarioSkipped(f"靶机上没有可执行的 Phantom: {_PHANTOM_BIN}")

    local_ip = _detect_local_ip(target.host)
    if not local_ip:
        raise ScenarioSkipped(f"无法确定本机面向 {target.host} 的回调地址")

    run_dir = Path(ctx.run_dir)
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    log_dir = run_dir / _LOG_DIR_NAME
    log_dir.mkdir(parents=True, exist_ok=True)
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    # 两步注入都只改临时副本：先写日志块，再打开 Demon 头兼容。
    injected_text = inject_logging_block(source_text, str(log_dir), _LOG_PREFIX)
    injected_text = inject_listener_legacy_mode(injected_text)
    temp_profile.write_text(injected_text, encoding="utf-8", newline="\n")

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    since = time.time()
    app_stdout = run_dir / _APP_STDOUT_NAME
    # v2 只从数据库 ts_listeners 捡 status='created' 行，不读 profile 的
    # Listeners 段；新 run 目录必须先 bootstrap 建表再 seed，否则端口永远不开。
    bootstrap_stdout = run_dir / _BOOTSTRAP_STDOUT_NAME
    with bootstrap_stdout.open("w", encoding="utf-8", newline="\n") as bootstrap_file:
        bootstrap_database(
            ctx.app.exe_path,
            temp_profile,
            run_dir,
            timeout=boot_timeout + _LOG_GRACE_SECS,
            stdout=bootstrap_file,
            extra_env={
                "SMARTLINK_LOG_DIR": str(log_dir),
                "SMARTLINK_LOG_PREFIX": _BOOTSTRAP_LOG_PREFIX,
            },
        )
    seed_listener_row(
        database_path_for(run_dir),
        name=_SEEDED_LISTENER_NAME,
        bind_port=listener_port,
        callback_host=local_ip,
    )
    callback_url = build_callback_url(local_ip, listener_port)
    # 本机 exe + 回环监控口径；配置里的远端 host 不参与本场景采样。
    settings = replace(load_app_monitor_settings(ctx.env), host="127.0.0.1")
    app_proc = None
    monitor = None
    remote_pid: int | None = None
    try:
        _kill_stale_remote_phantom(target)
        with app_stdout.open("w", encoding="utf-8", newline="\n") as stdout_file:
            app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=stdout_file,
                extra_env={
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _LOG_PREFIX,
                },
            )
            # 采样线程随 exe 一起开跑，覆盖冷启动峰值。
            monitor = AppResourceMonitor(settings, pid=app_proc.pid)
            monitor.configure()
            monitor.start()
            wait_for_port_or_exit(
                app_proc, "127.0.0.1", listener_port, timeout=boot_timeout
            )
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _LISTENER_READY_LINE,
            since=since, timeout=boot_timeout + _LOG_GRACE_SECS,
        )
        monitor.take_edge_sample("checkin_start")

        # 入站预检：连不通时要直接指向防火墙/网段，而不是伪装成 agent 不回连。
        connectivity = run_remote(
            target,
            f"timeout 3 bash -c 'exec 3<>/dev/tcp/{local_ip}/{listener_port}' "
            f"&& echo {_OPEN_MARKER} || echo RCTEST_CLOSED",
            timeout=_REMOTE_CMD_TIMEOUT_SECS,
        )
        if _OPEN_MARKER not in connectivity:
            raise ScenarioFailed(
                f"靶机连不到 {local_ip}:{listener_port}，请检查本机防火墙与网段"
            )

        # 启动命令统一由 lib.phantom_remote 拼：mkdir 必须早于重定向打开，
        # 否则目录不存在时后台子 shell 立刻死、$! 变成死 PID（详见该函数注释）。
        start_command = build_phantom_start_command(
            callback_url,
            binary=_PHANTOM_BIN,
            remote_dir=_REMOTE_DIR,
            remote_log=_REMOTE_LOG,
            sleep_delay_ms=_SLEEP_DELAY_MS,
            sleep_jitter=_SLEEP_JITTER,
        )
        start_output = run_remote(target, start_command, timeout=_REMOTE_CMD_TIMEOUT_SECS)
        pid_match = re.search(rf"{_PID_MARKER}(\d+)", start_output)
        if pid_match is None:
            raise ScenarioFailed(f"无法从远端启动回显里取出 PID: {start_output!r}")
        remote_pid = int(pid_match.group(1))

        # 探活节流：两个轮询共用同一时间戳，避免每 0.2 秒开一次 SSH。
        last_probe = [0.0]

        def _probe_if_due() -> None:
            """到点才探活；远端退出立即失败，避免空等满预算。"""
            now = time.monotonic()
            if now - last_probe[0] < _LIVENESS_PROBE_SECS:
                return
            last_probe[0] = now
            if not _remote_alive(target, remote_pid):
                raise ScenarioFailed(f"靶机 Phantom（PID {remote_pid}）提前退出")

        def _count(port: int) -> int:
            """ESTABLISHED 轮询：先探活，再数本机连接。"""
            _probe_if_due()
            return count_established(port)

        checkin_budget = float(ctx.timeouts.agent_checkin)
        deadline = time.monotonic() + checkin_budget
        established = wait_for_established(
            listener_port, timeout=checkin_budget, counter=_count
        )

        def _count_rows(db_path) -> int | None:
            """落库轮询：同样先探活，再读 ts_agents。"""
            _probe_if_due()
            return count_agents_in_sqlite(db_path)

        agent_rows = wait_for_agent_row(
            database_path_for(run_dir),
            timeout=max(deadline - time.monotonic(), _MIN_AGENT_ROW_TIMEOUT_SECS),
            counter=_count_rows,
        )
        monitor.take_edge_sample("checkin_end")
        if monitor.mode == "disabled":
            resource_note = f"资源监控已关闭（{monitor.disable_reason}）"
        else:
            resource_note = f"资源 {format_samples_for_output(monitor.samples)}"
            limit_errors = assert_resource_limits(
                settings, monitor.max_cpu, monitor.max_rss_kb, bool(monitor.samples)
            )
            if limit_errors:
                raise ScenarioFailed("；".join(limit_errors))
        print(
            f"  回调 {callback_url}；listener {listener_port} 上 "
            f"ESTABLISHED={established}，ts_agents 行数={agent_rows}，{resource_note}"
        )
    except Exception as exc:
        raise ScenarioFailed(
            _describe_failure(
                exc,
                target=target,
                remote_pid=remote_pid,
                remote_tail=_fetch_remote_tail(target),
                log_dir=log_dir,
                since=since,
                app_proc=app_proc,
            )
        ) from exc
    finally:
        if monitor is not None:
            monitor.stop()
        if remote_pid is not None:
            kill_linux_process_by_pid(target, remote_pid, log_prefix="  [phantom]")
        # 兜底清一次：远端可能另有残留实例（例如端口冲突后遗留的旧进程）。
        try:
            run_remote(
                target,
                f"pkill -9 -f '{_STALE_PATTERN}' 2>/dev/null || true",
                timeout=_REMOTE_CMD_TIMEOUT_SECS,
            )
        except Exception as exc:
            print(f"  [warn] 收尾清理靶机 Phantom 失败（忽略）: {exc}")
        if app_proc is not None:
            stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))