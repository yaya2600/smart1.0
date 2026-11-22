"""场景 33：网络损伤下的 Phantom 回连（靶机 tc netem 200 ms / 3% 丢包）。

在场景 32 的基线之上，先给靶机回连端口挂单向 netem（仅 dport=listener），
再拉起 Phantom 走完整 DEMON_INIT。SSH 走默认波段，不会被自己的损伤拖死。

判定：
- 损伤生效：tc 文本含 netem / delay / loss，过滤器含 listener 端口，且实测
  TCP 建连中位数比净链路抬高 >= 150 ms。
- 回连成功：ESTABLISHED >= 1 且 ts_agents >= 1。
- 现场干净：收尾后 tc qdisc show 不再含 netem。

跳过：非 Windows / 无 exe 或 run_dir / 50199 被占 / 未配 Linux 靶机 /
agents.available 无 phantom / SSH 不通 / 靶机无 phantom 或 iproute2 /
解析不到出口网卡 / 网卡上已有他人 netem。
"""

from __future__ import annotations

import re
import sys
import time
from dataclasses import replace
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
from lib.app_resource_monitor import (
    AppResourceMonitor,
    assert_resource_limits,
    format_samples_for_output,
    load_app_monitor_settings,
)
from lib.deploy import DeployError, kill_linux_process_by_pid, preflight_ssh, run_remote
from lib.netem import (
    BASELINE_ATTEMPTS,
    IMPAIRED_ATTEMPTS,
    IMPAIR_MIN_DELTA_MS,
    REMOTE_CMD_TIMEOUT_SECS,
    apply_impairment,
    arm_watchdog,
    assert_impairment,
    detect_local_ip,
    kill_watchdog,
    measure_connect_ms,
    median,
    remove_impairment,
    resolve_iface,
    resolve_remote_bin,
    show_qdisc,
)
from lib.phantom_remote import (
    PHANTOM_BIN,
    PID_MARKER,
    REMOTE_DIR,
    REMOTE_LOG,
    STALE_PATTERN,
    build_phantom_start_command,
    describe_failure,
    kill_stale_phantom,
    remote_alive,
)
from lib.wait import ScenarioFailed

DESCRIPTION = "Phantom 回连（tc netem 200ms 延迟 + 3% 丢包）"
WINDOWS_REQUIRED = True

#: 启动等待下限（秒）：Tauri 壳冷启动 + listener 初始化。
_MIN_BOOT_TIMEOUT_SECS = 60.0
#: 端口就绪后再等 listener 日志的额外预算（秒）。
_LOG_GRACE_SECS = 30.0
#: ESTABLISHED 命中后留给 ts_agents 落库的最短预算（秒）。
_MIN_AGENT_ROW_TIMEOUT_SECS = 5.0
#: 远端探活最小间隔（秒）；每次探活都是一次 SSH，不能太密。
_LIVENESS_PROBE_SECS = 5.0
#: 损伤链路下 checkin 预算的额外放宽（秒）：3% 丢包会触发 TCP 重传。
_IMPAIRMENT_EXTRA_BUDGET_SECS = 30.0

#: 临时 profile 与本地产物文件名。
_TEMP_PROFILE_NAME = "profile.yaotl"
_LOG_DIR_NAME = "logs"
_LOG_PREFIX = "master-netem"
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



def run(ctx) -> None:
    """在损伤链路上拉起 Phantom，验证回连与建档。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("本场景要求 master 跑在 Windows 本机，非 Windows 跳过")
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile，跳过回连场景")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化，跳过回连场景")
    if ctx.linux is None:
        raise ScenarioSkipped("未配置 Linux 靶机（targets.toml），跳过损伤回连场景")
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

    # iproute2 的两个工具都按“绝对路径优先、PATH 兜底”解析。
    tc_bin = resolve_remote_bin(target, ("/usr/sbin/tc", "/sbin/tc", "tc"))
    if tc_bin is None:
        raise ScenarioSkipped("靶机上没有 tc（iproute2），跳过网络损伤回连")
    ip_bin = resolve_remote_bin(target, ("/usr/sbin/ip", "/sbin/ip", "ip"))
    if ip_bin is None:
        raise ScenarioSkipped("靶机上没有 ip（iproute2），无法解析出口网卡")

    local_ip = detect_local_ip(target.host)
    if not local_ip:
        raise ScenarioSkipped(f"无法确定本机面向 {target.host} 的回调地址")
    iface = resolve_iface(target, ip_bin, local_ip)
    if not iface:
        raise ScenarioSkipped(f"无法从靶机路由表解析到 {local_ip} 的出口网卡")

    before_qdisc = show_qdisc(target, tc_bin, iface, stats=False)
    if "netem" in before_qdisc:
        raise ScenarioSkipped(f"靶机 {iface} 上已有他人 netem 残留，先人工清理再跑")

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
    watchdog_pid: int | None = None
    impairment_on = False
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

        # 先在净链路取基线：损伤后的差值就是过滤器是否命中的实证。
        baseline = measure_connect_ms(target, local_ip, listener_port, BASELINE_ATTEMPTS)
        if not baseline:
            raise ScenarioFailed(
                f"净链路下靶机连不到 {local_ip}:{listener_port}，请检查本机防火墙与网段"
            )

        watchdog_pid = arm_watchdog(target, tc_bin, iface)
        apply_impairment(target, tc_bin, iface, listener_port)
        impairment_on = True
        assert_impairment(target, tc_bin, iface, listener_port)

        impaired = measure_connect_ms(
            target, local_ip, listener_port, IMPAIRED_ATTEMPTS
        )
        if not impaired:
            raise ScenarioFailed(
                f"损伤链路下靶机连不到 {local_ip}:{listener_port}"
                "（200 ms 延迟 + 3% 丢包不应导致全部失败）"
            )
        delta = median(impaired) - median(baseline)
        if delta < IMPAIR_MIN_DELTA_MS:
            raise ScenarioFailed(
                f"网卡 {iface} 上的 netem 未生效：净链路中位 {median(baseline)} ms，"
                f"损伤链路中位 {median(impaired)} ms，差值 {delta} ms"
                f" < {IMPAIR_MIN_DELTA_MS} ms"
            )

        # 启动命令统一由 lib.phantom_remote 拼：mkdir 必须早于重定向打开，
        # 否则目录不存在时后台子 shell 立刻死、$! 变成死 PID（详见该函数注释）。
        start_command = build_phantom_start_command(
            callback_url,
            binary=PHANTOM_BIN,
            remote_dir=REMOTE_DIR,
            remote_log=REMOTE_LOG,
            sleep_delay_ms=_SLEEP_DELAY_MS,
            sleep_jitter=_SLEEP_JITTER,
        )
        start_output = run_remote(
            target, start_command, timeout=REMOTE_CMD_TIMEOUT_SECS
        )
        pid_match = re.search(rf"{PID_MARKER}(\d+)", start_output)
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
            if not remote_alive(target, remote_pid):
                raise ScenarioFailed(f"靶机 Phantom（PID {remote_pid}）提前退出")

        def _count(port: int) -> int:
            """ESTABLISHED 轮询：先探活，再数本机连接。"""
            _probe_if_due()
            return count_established(port)

        # 损失链路上 TCP 会重传，预算比场景 32 多留 30 秒。
        checkin_budget = float(ctx.timeouts.agent_checkin) + _IMPAIRMENT_EXTRA_BUDGET_SECS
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
        qdisc_stats = show_qdisc(target, tc_bin, iface, stats=True)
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
            f"  回调 {callback_url}；网卡 {iface}；建连中位 "
            f"{median(baseline)} ms → {median(impaired)} ms（+{delta} ms）；"
            f"ESTABLISHED={established}；ts_agents 行数={agent_rows}；{resource_note}"
        )
        print("  tc -s qdisc 证据:")
        print(qdisc_stats.rstrip())
    except Exception as exc:
        try:
            app_logs = find_new_log_files(log_dir, _LOG_PREFIX, since)
        except OSError:
            app_logs = []
        raise ScenarioFailed(
            describe_failure(
                exc, target=target, remote_pid=remote_pid,
                app_proc=app_proc, app_logs=app_logs,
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
                f"pkill -9 -f '{STALE_PATTERN}' 2>/dev/null || true",
                timeout=REMOTE_CMD_TIMEOUT_SECS,
            )
        except Exception as exc:
            print(f"  [warn] 收尾清理靶机 Phantom 失败（忽略）: {exc}")
        # 摘损伤必须早于停止应用：先恢复网络，再收本机进程。
        if impairment_on:
            remove_impairment(target, tc_bin, iface)
        if watchdog_pid is not None:
            kill_watchdog(target, watchdog_pid)
        if app_proc is not None:
            stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))