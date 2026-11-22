"""场景 34：Phantom 在 master 重启后自动重注册。

背景：Phantom 旧实现只给初始注册 3 次预算，master 重启后代理会在几次
失败后退出，永久失联。新版在主循环里累计连续失败，达到阈值后清空会话
状态并进入无限重试注册；本场景直接验证这条恢复链路。

步骤：起临时 profile 的 listener → SSH 拉起 Phantom → 等 checkin 落库 →
杀掉 master 并**保持停机到 Phantom 自己判定会话失效**（连续失败达阈值）→
用同一个 profile / 数据库重启 → 观察 Phantom 日志出现新的
`registration complete`，并在 SQLite 里看到重启后仍有 active=1 且
`last_call_in` 更新的记录。

为什么不立即重启：Phantom 心跳间隔 1 s、阈值 3 次，停机窗口短于 3 个
心跳周期时它一次都不会失败，恢复链路根本不会被触发（这是本轮之前的
假失败根因）。因此恢复前必须先等到 `session appears dead`。

跳过：非 Windows / 无 exe 或 run_dir / 50199 被占 / 无 Linux 靶机 /
agents.available 无 phantom / SSH 不通 / 靶机无 phantom。
失败：重启前后应用异常退出、listener 未恢复、停机窗口内没有失效日志、
90 秒内没有新的注册完成日志、数据库没有重启后的活跃记录。
通过：重启后确认到新一次注册完成 + 新 checkin 落库。
"""

from __future__ import annotations

import sys
import time
from datetime import datetime, timezone
from pathlib import Path

from lib import ScenarioSkipped
from lib.agent_checkin import (
    build_callback_url,
    count_agents_in_sqlite,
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
from lib.deploy import DeployError, kill_linux_process_by_pid, preflight_ssh, run_remote
from lib.phantom_recovery import (
    PHANTOM_BIN,
    REGISTRATION_DONE_LINE,
    REMOTE_CMD_TIMEOUT_SECS,
    detect_local_ip,
    latest_row_identity,
    remote_line_count,
    start_remote_phantom,
    wait_active_row_since,
    wait_recovery_logs,
    wait_session_dead,
)
from lib.phantom_remote import describe_failure, kill_stale_phantom
from lib.wait import ScenarioFailed

DESCRIPTION = "Phantom 在 master 重启后自动重注册"
WINDOWS_REQUIRED = True

#: 靶机入站预检标记：能连通本机 listener 才继续拉起 Phantom。
_OPEN_MARKER = "RCTEST_OPEN"

#: 启动等待下限（秒）：Tauri 壳冷启动 + listener 初始化。
_MIN_BOOT_TIMEOUT_SECS = 60.0
#: 端口就绪后再等 listener 日志的额外预算（秒）。
_LOG_GRACE_SECS = 30.0
#: 停机窗口上限（秒）：够 Phantom 累计 3 次心跳失败并打失效日志。
#: 心跳 1 s + 远端日志轮询 2 s，正常 8 s 内命中；45 s 只是兜底。
_MASTER_DOWN_TIMEOUT_SECS = 45.0
#: 重启后等待重注册完成的总预算（秒）。
#: 注册退避上限 8 s，正常 15 s 内完成，90 s 用来吸收机器慢的抖动。
_RECOVERY_TIMEOUT_SECS = 90.0

#: 临时 profile 与本地产物文件名。
_TEMP_PROFILE_NAME = "profile.yaotl"
_LOG_DIR_NAME = "logs"
_LOG_PREFIX = "master-rereg"
_APP_STDOUT_NAME = "app-stdout.log"
_BOOTSTRAP_STDOUT_NAME = "app-bootstrap.log"
_BOOTSTRAP_LOG_PREFIX = "master-bootstrap"
#: 预写 listener 名称与场景 30 保持一致，共用 run 目录时覆盖同一行。
_SEEDED_LISTENER_NAME = "default"

#: listener 就绪日志行（edge/src/listeners/manager/lifecycle.rs）。
_LISTENER_READY_LINE = "listener started"


def run(ctx) -> None:
    """启动 listener → 拉起 Phantom → 停机到达阈值 → 重启 master → 验证重注册。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("本场景要求 master 跑在 Windows 本机，非 Windows 跳过")
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile，跳过")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化，跳过")
    if ctx.linux is None:
        raise ScenarioSkipped("未配置 Linux 靶机（targets.toml），跳过")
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
        f"test -x {PHANTOM_BIN} && echo RCTEST_BIN_OK || echo RCTEST_BIN_MISSING",
        timeout=REMOTE_CMD_TIMEOUT_SECS,
    )
    if "RCTEST_BIN_OK" not in probe:
        raise ScenarioSkipped(f"靶机上没有可执行的 Phantom: {PHANTOM_BIN}")

    local_ip = detect_local_ip(target.host)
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
    callback_url = build_callback_url(local_ip, listener_port)
    db_path = database_path_for(run_dir)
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
    app_proc = None
    remote_pid: int | None = None
    try:
        kill_stale_phantom(target)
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
            wait_for_port_or_exit(
                app_proc, "127.0.0.1", listener_port, timeout=boot_timeout
            )
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _LISTENER_READY_LINE,
            since=time.time(), timeout=boot_timeout + _LOG_GRACE_SECS,
        )

        connectivity = run_remote(
            target,
            f"timeout 3 bash -c 'exec 3<>/dev/tcp/{local_ip}/{listener_port}' "
            f"&& echo {_OPEN_MARKER} || echo RCTEST_CLOSED",
            timeout=REMOTE_CMD_TIMEOUT_SECS,
        )
        if _OPEN_MARKER not in connectivity:
            raise ScenarioFailed(
                f"靶机连不到 {local_ip}:{listener_port}，请检查本机防火墙与网段"
            )

        remote_pid = start_remote_phantom(target, callback_url)
        checkin_budget = float(ctx.timeouts.agent_checkin)
        wait_for_established(listener_port, timeout=checkin_budget)
        rows_before = wait_for_agent_row(
            db_path, timeout=max(checkin_budget, 5.0),
            counter=lambda _db: count_agents_in_sqlite(db_path),
        )
        before = latest_row_identity(db_path)
        if before is None:
            raise ScenarioFailed("首次 checkin 后数据库里没有可读取的 agent 记录")
        agent_id_before, last_seen_before = before
        done_baseline = max(remote_line_count(target, REGISTRATION_DONE_LINE), 1)
        print(
            f"  首次注册完成：agent 0x{agent_id_before:08X}，ts_agents 行数={rows_before}，"
            f"last_call_in={last_seen_before}，注册完成日志基线={done_baseline}"
        )

        # 关键动作：停掉 master，并保持停机到 Phantom 自己判定会话失效。
        stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))
        down_since = time.monotonic()
        print("  已停止 master；等待 Phantom 连续失败触发会话失效")
        dead_lines = wait_session_dead(
            target, remote_pid, _MASTER_DOWN_TIMEOUT_SECS
        )
        print(
            f"  ✓ Phantom 已判定会话失效：停机 {time.monotonic() - down_since:.1f}s，"
            f"`{REGISTRATION_DONE_LINE}` 前失效日志 {dead_lines} 行；开始重启 master"
        )

        restart_since = time.time()
        restart_utc = datetime.now(timezone.utc)
        with app_stdout.open("a", encoding="utf-8", newline="\n") as stdout_file:
            # 重启段必须沿用同一套日志环境：缺 SMARTLINK_LOG_DIR/PREFIX 时进程会
            # 回落到 %LOCALAPPDATA% 默认日志，下面的 listener started 断言就永远
            # 扫不到本次 run 的 logs/。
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
            wait_for_port_or_exit(
                app_proc, "127.0.0.1", listener_port, timeout=boot_timeout
            )
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _LISTENER_READY_LINE,
            since=restart_since, timeout=boot_timeout + _LOG_GRACE_SECS,
        )

        seen_dead, seen_done = wait_recovery_logs(
            target,
            remote_pid,
            dead_baseline=dead_lines,
            done_baseline=done_baseline,
            timeout=_RECOVERY_TIMEOUT_SECS,
        )
        recovered_agent, recovered_last_seen = wait_active_row_since(
            db_path, restart_utc, _RECOVERY_TIMEOUT_SECS
        )
        wait_for_established(
            listener_port,
            timeout=max(float(ctx.timeouts.agent_checkin), 10.0),
            counter=lambda _port: count_established(listener_port),
        )
        print(
            f"  ✓ master 重启后恢复：失效日志 {seen_dead} 行、"
            f"`{REGISTRATION_DONE_LINE}` {seen_done} 行；"
            f"agent 0x{recovered_agent:08X} active=1，last_call_in={recovered_last_seen}"
        )
    except Exception as exc:
        try:
            app_logs = find_new_log_files(log_dir, _LOG_PREFIX, 0.0)
        except OSError:
            app_logs = []
        detail = describe_failure(
            exc,
            target=target,
            remote_pid=remote_pid,
            app_proc=app_proc,
            app_logs=app_logs,
        )
        raise ScenarioFailed(detail) from exc
    finally:
        if remote_pid is not None:
            kill_linux_process_by_pid(target, remote_pid, log_prefix="  [phantom]")
        kill_stale_phantom(target)
        if app_proc is not None:
            stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))