"""场景 37：屏幕流 2601 出帧 + 损伤链路 + 10 秒断链恢复。

本机起 SmartLink（非 legacy listener，ECDH）与 Specter。Specter 按 2590
载荷把屏幕 UDP 发到本机中继 127.0.0.1:2607，中继再转给应用 2601，于是
可以在不改内核参数的前提下对双向流量注入延迟/抖动/丢包，或暂停 10 秒
模拟断链。

判定：
1. 下发屏幕流后 12 秒内出现第一条帧汇统计（5 秒一条）；
2. 基线 11 秒内 stored 严格递增，fps ≥ 5；
3. 损伤阶段 20 秒（单方向 100ms ± 20ms、3% 丢包，约 200ms RTT）中
   确实发生了注入丢包，stored 持续增长，平均 fps ≥ 5，malformed 增量 ≤ 5；
4. 暂停 10 秒期间中继零转发，恢复后 stored 继续增长，
   恢复窗口内 fps ≥ 基线 80%，malformed 增量 ≤ 5，两侧进程存活。

断链时长选 10 秒：小于 keepalive 判死阈值 30 秒
（common/src/screen/keepalive.rs:25-38），也小于 UDP 条目空闲释放 60 秒
（core/src/screen_udp.rs:118），因此应用不应把 peer 判死或重置通道。
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

from lib import ScenarioSkipped
from lib.agent_checkin import (build_callback_url, build_specter_command,
    resolve_specter_exe, tail_text, wait_for_agent_row, wait_for_established)
from lib.app_boot import (SINGLE_INSTANCE_PORT, count_established,
    database_path_for, find_new_log_files, inject_logging_block,
    parse_profile_listener_port, port_in_use, seed_listener_row, start_app,
    stop_process, wait_for_database, wait_for_log_line, wait_for_port_or_exit,
    wake_desktop, webview_debug_env)
from lib.kcp_download import (invoke_cdp_helper, new_agent_id_for_host,
    read_agent_ids_for_host, read_public_key_from_db, read_public_key_from_logs,
    resolve_cdp_runner)
from lib.screen_udp_probe import (RELAY_PORT, StatsProbe, UdpRelay,
    screen_payload)
from lib.wait import ScenarioFailed

DESCRIPTION = "屏幕流 2601 出帧 + 损伤链路 + 10 秒断链恢复"
WINDOWS_REQUIRED = True

#: 启动等待下限 / 日志宽限 / 落库下限（秒），以及 CDP 下发与端口就绪预算（秒）。
_MIN_BOOT_TIMEOUT_SECS, _LOG_GRACE_SECS, _MIN_AGENT_ROW_TIMEOUT_SECS = 60.0, 30.0, 5.0
_CDP_TIMEOUT_SECS, _CDP_READY_TIMEOUT_SECS = 120.0, 60.0
#: 屏幕通道建立上限、首条统计上限、基线 / 暂停 / 恢复采样窗口（秒）。
_CHANNEL_TIMEOUT_SECS, _FIRST_STATS_TIMEOUT_SECS = 30.0, 12.0
_BASELINE_SECS, _PAUSE_SECS, _RECOVER_SECS = 11.0, 10.0, 11.0
#: 恢复后等第一条统计的上限（秒）；首条是跨暂停的补记，fps 偏低属正常。
_RECOVER_STATS_TIMEOUT_SECS = 20.0
#: 基线 fps 下限、恢复比例、malformed 允许增量。
_MIN_BASELINE_FPS, _RECOVERY_RATIO, _MAX_MALFORMED_DELTA = 5.0, 0.8, 5
#: 损伤链路阶段：单方向 100ms ± 20ms、3% 丢包，往返约 200ms RTT；
#: 采样 20 秒，要求平均 fps ≥ 5（与场景 38/39 的屏幕出帧最低门槛一致）
#: 且 malformed 不持续增长；不额外要求 20 fps，避免软件编码器误判。
_IMPAIR_DELAY_MS, _IMPAIR_JITTER_MS, _IMPAIR_LOSS = 100.0, 20.0, 0.03
_IMPAIR_SEED, _IMPAIR_SECS = 37, 20.0
_IMPAIR_MIN_FPS, _IMPAIR_MAX_MALFORMED_DELTA = 5.0, 5
#: 关闭损伤后等在途延迟包排空的时长，单位秒，避免污染暂停阶段判定。
_IMPAIR_SETTLE_SECS = 0.5
#: 让暂停前在途包落地的等待，单位秒。
_PAUSE_SETTLE_SECS = 0.3
#: 本机 Specter 的回连源地址（外部地址列落 127.0.0.1）。
_LOCAL_HOST = "127.0.0.1"
#: WebView2 调试端口，必须与 extra_env 一致。
_CDP_PORT = 9333

_TEMP_PROFILE_NAME, _LOG_DIR_NAME, _LOG_PREFIX = "profile.yaotl", "logs", "master-screen"
_BOOTSTRAP_LOG_PREFIX, _BOOT_READY_LINE = "screen-bootstrap", "SmartLink 单进程核心已启动"
_LISTENER_READY_LINE, _SCREEN_CHANNEL_LINE = "listener started", "screen udp channel established"
_SEEDED_LISTENER_NAME = "default"
_APP_STDOUT_NAME, _AGENT_STDOUT_NAME = "app-stdout.log", "specter-stdout.log"
_BOOTSTRAP_STDOUT_NAME, _STUB_REMOTE_NAME = "bootstrap-stdout.log", "screen-only.stub"
_SPECTER_IMAGE, _KILL_TIMEOUT_SECS = "specter.exe", 15.0
_CDP_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "invoke_cdp.mjs"
_HELPER_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "dxgi_dynamic_window.ps1"
_HELPER_WARMUP_SECS = 5.0


def _specter_env() -> dict[str, str]:
    """干净环境 + 固定日志级别：脱掉 RUST_LOG 残留，保留 agent 调试行。"""
    env = dict(os.environ)
    env.pop("RUST_LOG", None)
    env["RUST_LOG"] = "specter=info,specter::agent=debug"
    return env


def _kill_stale_specter() -> None:
    """清掉上一轮残留 Specter；单例互斥量会让新进程静默退出。"""
    try:
        subprocess.run(
            ["taskkill", "/F", "/IM", _SPECTER_IMAGE],
            capture_output=True,
            text=True,
            timeout=_KILL_TIMEOUT_SECS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        print(f"  [warn] 清理残留 Specter 失败（忽略）: {exc}")


def _describe_failure(exc, *, log_dir, since, app_proc, agent_proc, relay) -> str:
    """把异常与两侧现场拼成一条可复制的失败信息。"""
    lines = [
        str(exc),
        f"应用退出码: {app_proc.poll() if app_proc is not None else '未启动'}",
        f"Specter 退出码: {agent_proc.poll() if agent_proc is not None else '未启动'}",
        f"中继转发计数: agent->app={relay.forwarded_from_agent} "
        f"app->agent={relay.forwarded_to_agent}，注入丢包: "
        f"agent->app={relay.dropped_from_agent} app->agent={relay.dropped_to_agent}",
    ]
    if (agent_tail := tail_text(log_dir.parent / _AGENT_STDOUT_NAME)):
        lines.extend(["--- Specter stdout 尾部 ---", agent_tail])
    app_logs = find_new_log_files(log_dir, _LOG_PREFIX, since)
    if app_logs and (app_tail := tail_text(app_logs[-1])):
        lines.extend([f"--- {app_logs[-1].name} 尾部 ---", app_tail])
    return "\n".join(lines)


def run(ctx) -> None:
    """起应用与 Specter，经中继采帧，暂停 10 秒后核对恢复。"""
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
    node_exe, cdp_script = cdp_runner

    run_dir = Path(ctx.run_dir)
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    log_dir = run_dir / _LOG_DIR_NAME
    log_dir.mkdir(parents=True, exist_ok=True)
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    injected = inject_logging_block(source_text, str(log_dir), _LOG_PREFIX, log_format="Json")
    temp_profile.write_text(injected, encoding="utf-8", newline="\n")

    try:
        relay = UdpRelay()
    except OSError as exc:
        raise ScenarioFailed(
            f"UDP 中继无法绑定 127.0.0.1:{RELAY_PORT}（端口被占？）: {exc}"
        ) from exc

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    database_timeout = boot_timeout + _LOG_GRACE_SECS
    app_stdout, agent_stdout = run_dir / _APP_STDOUT_NAME, run_dir / _AGENT_STDOUT_NAME
    bootstrap_stdout = run_dir / _BOOTSTRAP_STDOUT_NAME
    db_path = database_path_for(run_dir)
    app_proc = agent_proc = helper_proc = None
    since = time.time()
    try:
        _kill_stale_specter()
        relay.start()
        # ---- 第一段：bootstrap 建库 ----
        bootstrap_since = time.time()
        with bootstrap_stdout.open("w", encoding="utf-8", newline="\n") as out:
            app_proc = start_app(
                ctx.app.exe_path, temp_profile, cwd=run_dir, stdout=out,
                extra_env={
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _BOOTSTRAP_LOG_PREFIX,
                },
            )
            wait_for_log_line(
                log_dir, _BOOTSTRAP_LOG_PREFIX, _BOOT_READY_LINE,
                since=bootstrap_since, timeout=database_timeout,
            )
            wait_for_database(run_dir, timeout=database_timeout)
        stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))
        app_proc = None

        # ---- 第二段：seed 非 legacy listener，正式启动并打开 CDP ----
        seed_listener_row(
            db_path, name=_SEEDED_LISTENER_NAME, bind_port=listener_port,
            callback_host=_LOCAL_HOST, legacy_mode=False,
        )
        since = time.time()
        with app_stdout.open("w", encoding="utf-8", newline="\n") as out:
            app_proc = start_app(
                ctx.app.exe_path, temp_profile, cwd=run_dir, stdout=out,
                extra_env={
                    **webview_debug_env(_CDP_PORT),
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _LOG_PREFIX,
                },
            )
            wait_for_port_or_exit(app_proc, "127.0.0.1", listener_port, timeout=boot_timeout)
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _LISTENER_READY_LINE,
            since=since, timeout=boot_timeout + _LOG_GRACE_SECS,
        )
        wait_for_port_or_exit(app_proc, "127.0.0.1", _CDP_PORT, timeout=_CDP_READY_TIMEOUT_SECS)

        public_key = read_public_key_from_logs(
            log_dir, _LOG_PREFIX, since, timeout=10.0
        ) or read_public_key_from_db(db_path, _SEEDED_LISTENER_NAME)
        if not public_key:
            raise ScenarioFailed("日志与 ts_listener_keypairs 都没有取到 listener 公钥")

        # 拉起前快照：本机回环地址上的历史 agent 全部排除，避免派错。
        known_agent_ids = set(read_agent_ids_for_host(db_path, _LOCAL_HOST))
        command = build_specter_command(
            specter_exe, build_callback_url(_LOCAL_HOST, listener_port),
            listener_pub_key=public_key,
        )
        with agent_stdout.open("w", encoding="utf-8", newline="\n") as agent_out:
            agent_proc = subprocess.Popen(
                command, cwd=str(run_dir), env=_specter_env(), stdout=agent_out,
                stderr=subprocess.STDOUT,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )

        def _guard() -> None:
            """采样前先看 agent 是否退出，避免空等满预算。"""
            exit_code = agent_proc.poll()
            if exit_code is not None:
                raise ScenarioFailed(f"Specter 提前退出，退出码 {exit_code}")

        checkin_budget = float(ctx.timeouts.agent_checkin)
        deadline = time.monotonic() + checkin_budget
        established = wait_for_established(
            listener_port, timeout=checkin_budget,
            counter=lambda port: (_guard(), count_established(port))[1],
        )
        # 数据库跨场景复用：只认本场景在本机回环地址上新增的那一行。
        agent_rows = wait_for_agent_row(
            db_path,
            timeout=max(deadline - time.monotonic(), _MIN_AGENT_ROW_TIMEOUT_SECS),
            counter=lambda path: (
                _guard(),
                len(set(read_agent_ids_for_host(path, _LOCAL_HOST)) - known_agent_ids),
            )[1],
        )
        agent_id = new_agent_id_for_host(db_path, _LOCAL_HOST, known_agent_ids)
        # Rust 只按十六进制解析 agent_id；必须是 8 位大写 hex
        # （common/src/domain/agents.rs:224）。
        demon_id = f"{agent_id:08X}"

        # 外部动态窗口保证桌面有持续像素变化（同时注入一次输入唤醒空闲 DWM）。
        powershell = shutil.which("powershell") or shutil.which("powershell.exe") or "powershell.exe"
        helper_proc = subprocess.Popen(
            [powershell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(_HELPER_SCRIPT)],
            cwd=str(run_dir), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        time.sleep(_HELPER_WARMUP_SECS)
        wake_desktop()

        # 下发 2590：屏幕流发到中继 2607，而不是应用 2601。
        start_since = time.time()
        invoke_cdp_helper(
            node_exe, cdp_script, agent_id=demon_id,
            remote_path=str(run_dir / _STUB_REMOTE_NAME),
            payload_b64=screen_payload("127.0.0.1", RELAY_PORT),
            cdp_port=_CDP_PORT, mode="start", timeout=_CDP_TIMEOUT_SECS,
        )
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _SCREEN_CHANNEL_LINE,
            since=start_since, timeout=_CHANNEL_TIMEOUT_SECS,
        )

        probe = StatsProbe(log_dir, _LOG_PREFIX, agent_id)
        try:
            first = probe.wait_first(_FIRST_STATS_TIMEOUT_SECS)
        except TimeoutError as exc:
            raise ScenarioFailed(f"屏幕流已建链但没出统计: {exc}") from exc

        baseline = probe.sample(_BASELINE_SECS)
        if len(baseline) < 2:
            raise ScenarioFailed(f"基线窗口只采到 {len(baseline)} 条统计，至少需要 2 条")
        for prev, cur in zip(baseline, baseline[1:]):
            if cur["stored"] <= prev["stored"]:
                raise ScenarioFailed(
                    f"基线 stored 未递增: {prev['stored']} -> {cur['stored']}"
                )
        baseline_fps = baseline[-1]["fps"]
        if baseline_fps < _MIN_BASELINE_FPS:
            raise ScenarioFailed(f"基线 fps={baseline_fps:.2f} < {_MIN_BASELINE_FPS}")
        # 损伤阶段：开双向 200ms RTT + 3% 丢包，验证 FEC/NACK/节流重传仍能保帧。
        relay.set_impairment(
            delay_ms=_IMPAIR_DELAY_MS,
            jitter_ms=_IMPAIR_JITTER_MS,
            loss_rate=_IMPAIR_LOSS,
            seed=_IMPAIR_SEED,
        )
        impaired = probe.sample(_IMPAIR_SECS)
        relay.set_impairment()
        time.sleep(_IMPAIR_SETTLE_SECS)
        if len(impaired) < 2:
            raise ScenarioFailed(
                f"损伤窗口只采到 {len(impaired)} 条统计，至少需要 2 条"
            )
        if relay.dropped_from_agent + relay.dropped_to_agent <= 0:
            raise ScenarioFailed("损伤阶段中继没有触发注入丢包，链路注入无效")
        for prev, cur in zip(impaired, impaired[1:]):
            if cur["stored"] <= prev["stored"]:
                raise ScenarioFailed(
                    f"损伤期 stored 未递增: {prev['stored']} -> {cur['stored']}"
                )
        # 第一条统计可能仍覆盖损伤切换前的窗口，稳态 fps 从后续行取平均。
        steady = impaired[1:]
        impaired_fps = sum(row["fps"] for row in steady) / len(steady)
        if impaired_fps < _IMPAIR_MIN_FPS:
            raise ScenarioFailed(
                f"损伤期平均 fps={impaired_fps:.2f} < {_IMPAIR_MIN_FPS}"
            )
        impaired_malformed_delta = (
            impaired[-1]["malformed"] - baseline[-1]["malformed"]
        )
        if impaired_malformed_delta > _IMPAIR_MAX_MALFORMED_DELTA:
            raise ScenarioFailed(
                f"损伤期 malformed 增加 {impaired_malformed_delta} > "
                f"{_IMPAIR_MAX_MALFORMED_DELTA}"
            )
        pre_stored, pre_malformed = impaired[-1]["stored"], impaired[-1]["malformed"]

        # 暂停：先让在途包落地，再确认整段窗口内零转发。
        relay.pause()
        time.sleep(_PAUSE_SETTLE_SECS)
        paused_count = relay.forwarded_from_agent
        time.sleep(_PAUSE_SECS)
        if relay.forwarded_from_agent != paused_count:
            raise ScenarioFailed("中继暂停期间仍在转发，断链模拟无效")
        relay.resume()

        try:
            probe.wait_first(_RECOVER_STATS_TIMEOUT_SECS)
        except TimeoutError as exc:
            raise ScenarioFailed(f"恢复后没有再出统计: {exc}") from exc
        post = probe.sample(_RECOVER_SECS)
        if not post:
            raise ScenarioFailed("恢复窗口没有新增统计行")
        post_last = post[-1]
        if post_last["stored"] <= pre_stored:
            raise ScenarioFailed(
                f"恢复后 stored 未超过断前: {pre_stored} -> {post_last['stored']}"
            )
        recovered_fps = max(row["fps"] for row in post)
        if recovered_fps < baseline_fps * _RECOVERY_RATIO:
            raise ScenarioFailed(
                f"恢复 fps={recovered_fps:.2f} < 基线 {baseline_fps:.2f} 的 "
                f"{_RECOVERY_RATIO:.0%}"
            )
        malformed_delta = post_last["malformed"] - pre_malformed
        if malformed_delta > _MAX_MALFORMED_DELTA:
            raise ScenarioFailed(f"恢复期 malformed 增加 {malformed_delta} > {_MAX_MALFORMED_DELTA}")
        if (app_exit := app_proc.poll()) is not None:
            raise ScenarioFailed(f"应用在恢复后退岀，退出码 {app_exit}")
        if (agent_exit := agent_proc.poll()) is not None:
            raise ScenarioFailed(f"Specter 在恢复后退岀，退出码 {agent_exit}")

        print(
            f"  listener {listener_port} ESTABLISHED={established}，ts_agents={agent_rows}，"
            f"agent_id={demon_id}，首条 stored={first['stored']}，"
            f"基线 fps={baseline_fps:.2f}，损伤期 fps={impaired_fps:.2f} "
            f"丢包注入={relay.dropped_from_agent + relay.dropped_to_agent} "
            f"malformed_delta={impaired_malformed_delta} stored={pre_stored}，"
            f"暂停 {_PAUSE_SECS:.0f}s 零转发，恢复 fps={recovered_fps:.2f} "
            f"stored={post_last['stored']} malformed_delta={malformed_delta}"
        )
    except Exception as exc:
        raise ScenarioFailed(
            _describe_failure(
                exc, log_dir=log_dir, since=since,
                app_proc=app_proc, agent_proc=agent_proc, relay=relay,
            )
        ) from exc
    finally:
        relay.close()
        if helper_proc is not None and helper_proc.poll() is None:
            helper_proc.terminate()
            try:
                helper_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                helper_proc.kill()
        if agent_proc is not None:
            stop_process(agent_proc)
        if app_proc is not None:
            stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))