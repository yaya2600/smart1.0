"""场景 39：纯 IPv6 回连与屏幕 UDP 出帧端到端验证。

本机起 SmartLink（非 legacy listener，ECDH）与 Specter，所有回连与屏幕流
地址只用 IPv6 回环 ``::1``：

1. 预写 listener 行：``hosts=["::1"]``、``host_bind="::"``，用
   ``build_callback_url("::1", port)`` 生成 ``http://[::1]:port`` 拉起 Specter；
2. 2590 屏幕流载荷把 UDP 端点指向 IPv6 中继 ``[::1]:2607``，中继再转发到
   应用的 ``[::1]:2601``，确保测试的是纯 IPv6 UDP 路径；
3. 判定：应用日志出现 ``screen udp channel established`` 且 peer 为
   ``[::1]:<中继口>``；首条 ``screen frame sink stats`` 出现；基线窗口
   stored 严格递增、fps ≥ 5；中继双向都有转发；两侧进程存活。

排除环境干扰：Specter 的 ``SPECTER_SCREEN_CAPTURE`` 不写死，宿主机设置时
通过环境继承原样透传（未设置则走 Specter 默认采集后端）。
"""

from __future__ import annotations

import json
import os
import shutil
import socket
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
from lib.screen_udp_probe import RELAY_PORT, StatsProbe, UdpRelay, screen_payload
from lib.wait import ScenarioFailed

DESCRIPTION = "纯 IPv6 回连 + 屏幕 UDP 出帧端到端验证"
WINDOWS_REQUIRED = True

#: 启动等待下限 / 日志宽限 / 落库下限（秒），以及 CDP 下发与端口就绪预算（秒）。
_MIN_BOOT_TIMEOUT_SECS, _LOG_GRACE_SECS, _MIN_AGENT_ROW_TIMEOUT_SECS = 60.0, 30.0, 5.0
_CDP_TIMEOUT_SECS, _CDP_READY_TIMEOUT_SECS = 120.0, 60.0
#: 屏幕通道建立上限、首条统计上限、基线采样窗口（秒）。
_CHANNEL_TIMEOUT_SECS, _FIRST_STATS_TIMEOUT_SECS = 30.0, 12.0
_BASELINE_SECS = 11.0
#: 基线 fps 下限与最少统计条数（统计每 5 秒一条，两行才能验证递增）。
_MIN_BASELINE_FPS, _MIN_BASELINE_ROWS = 5.0, 2
#: 纯 IPv6 场景使用的回环地址与 listener 绑定通配地址。
_LOCAL_HOST, _HOST_BIND = "::1", "::"
#: 应用日志里判定为 IPv6 loopback 的主机前缀（SocketAddr Display 带方括号）。
_IPV6_LOOPBACK_PREFIX = "[::1]:"
#: WebView2 调试端口，必须与 extra_env 一致。
_CDP_PORT = 9333

_TEMP_PROFILE_NAME, _LOG_DIR_NAME, _LOG_PREFIX = "profile.yaotl", "logs", "master-ipv6"
_BOOTSTRAP_LOG_PREFIX, _BOOT_READY_LINE = "ipv6-bootstrap", "SmartLink 单进程核心已启动"
_LISTENER_READY_LINE, _SCREEN_CHANNEL_LINE = "listener started", "screen udp channel established"
_SEEDED_LISTENER_NAME = "default"
_APP_STDOUT_NAME, _AGENT_STDOUT_NAME = "app-stdout.log", "specter-stdout.log"
_BOOTSTRAP_STDOUT_NAME, _STUB_REMOTE_NAME = "bootstrap-stdout.log", "screen-only.stub"
_SPECTER_IMAGE, _KILL_TIMEOUT_SECS = "specter.exe", 15.0
_CDP_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "invoke_cdp.mjs"
_HELPER_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "dxgi_dynamic_window.ps1"
_HELPER_WARMUP_SECS = 5.0


def _specter_env() -> dict[str, str]:
    """干净环境 + 固定日志级别：脱掉 RUST_LOG 残留，保留外部采集后端开关。

    ``SPECTER_SCREEN_CAPTURE`` 仅在宿主机已设置时原样透传，场景不强制写死。
    """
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


def _loopback_ipv6_available() -> bool:
    """本机能否绑定 IPv6 回环 ``::1``；禁用 IPv6 的环境直接跳过。"""
    try:
        probe = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    except OSError:
        return False
    try:
        probe.bind((_LOCAL_HOST, 0))
        return True
    except OSError:
        return False
    finally:
        probe.close()


def _channel_peer_from_line(line: str) -> str | None:
    """从 JSON 日志行提取 ``screen udp channel established`` 的 peer 字段。

    非目标消息或 JSON 损坏返回 ``None``；peer 缺失时按空串处理，交给调用方
    判失败，避免把“日志字段丢了”误当成“地址是 IPv4”。
    """
    try:
        record = json.loads(line)
    except json.JSONDecodeError:
        return None
    fields = record.get("fields") or {}
    if fields.get("message") != _SCREEN_CHANNEL_LINE:
        return None
    peer = fields.get("peer")
    return str(peer) if peer is not None else ""


def _channel_peer_from_logs(log_dir: Path, since: float) -> str:
    """扫描本轮日志，返回第一条建链日志里的 peer 文本；找不到返回空串。"""
    for path in find_new_log_files(log_dir, _LOG_PREFIX, since):
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for line in text.splitlines():
            if _SCREEN_CHANNEL_LINE not in line:
                continue
            peer = _channel_peer_from_line(line)
            if peer:
                return peer
    return ""


def _is_ipv6_loopback_peer(peer: str) -> bool:
    """判定 peer 是否为 IPv6 回环 ``[::1]:<port>`` 形式。"""
    if not peer.startswith(_IPV6_LOOPBACK_PREFIX):
        return False
    port_text = peer[len(_IPV6_LOOPBACK_PREFIX):]
    return port_text.isdigit() and 0 < int(port_text) <= 65535


def _describe_failure(exc, *, log_dir, since, app_proc, agent_proc, relay) -> str:
    """把异常与两侧现场拼成一条可复制的失败信息。"""
    lines = [
        str(exc),
        f"应用退出码: {app_proc.poll() if app_proc is not None else '未启动'}",
        f"Specter 退出码: {agent_proc.poll() if agent_proc is not None else '未启动'}",
        f"中继转发计数: agent->app={relay.forwarded_from_agent} "
        f"app->agent={relay.forwarded_to_agent}，最近 agent 地址: {relay.agent_addr}",
    ]
    if (agent_tail := tail_text(log_dir.parent / _AGENT_STDOUT_NAME)):
        lines.extend(["--- Specter stdout 尾部 ---", agent_tail])
    app_logs = find_new_log_files(log_dir, _LOG_PREFIX, since)
    if app_logs and (app_tail := tail_text(app_logs[-1])):
        lines.extend([f"--- {app_logs[-1].name} 尾部 ---", app_tail])
    return "\n".join(lines)


def run(ctx) -> None:
    """起应用与 Specter 走纯 IPv6 回连，经 IPv6 中继采帧并校验基线。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("Specter 是 Windows 可执行文件，非 Windows 主机跳过")
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化")
    if not _loopback_ipv6_available():
        raise ScenarioSkipped("本机 IPv6 回环 ::1 不可用，跳过纯 IPv6 场景")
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
        relay = UdpRelay(host=_LOCAL_HOST)
    except OSError as exc:
        raise ScenarioFailed(
            f"IPv6 UDP 中继无法绑定 [{_LOCAL_HOST}]:{RELAY_PORT}（端口被占？）: {exc}"
        ) from exc
    relay_port = relay.local_port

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

        # ---- 第二段：seed 纯 IPv6 listener，正式启动并打开 CDP ----
        seed_listener_row(
            db_path, name=_SEEDED_LISTENER_NAME, bind_port=listener_port,
            callback_host=_LOCAL_HOST, host_bind=_HOST_BIND, legacy_mode=False,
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
            wait_for_port_or_exit(app_proc, _LOCAL_HOST, listener_port, timeout=boot_timeout)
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

        # 拉起前快照：只排除 IPv6 回环上的历史 agent，避免派错。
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
        # 数据库跨场景复用：只认本场景在 ::1 上新增的那一行。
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

        # 下发 2590：屏幕流发到 IPv6 中继 [::1]:2607，而不是直连应用。
        start_since = time.time()
        invoke_cdp_helper(
            node_exe, cdp_script, agent_id=demon_id,
            remote_path=str(run_dir / _STUB_REMOTE_NAME),
            payload_b64=screen_payload(_LOCAL_HOST, relay_port),
            cdp_port=_CDP_PORT, mode="start", timeout=_CDP_TIMEOUT_SECS,
        )
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _SCREEN_CHANNEL_LINE,
            since=start_since, timeout=_CHANNEL_TIMEOUT_SECS,
        )
        channel_peer = _channel_peer_from_logs(log_dir, since)
        if channel_peer != f"{_IPV6_LOOPBACK_PREFIX}{relay_port}":
            raise ScenarioFailed(
                f"屏幕 UDP 建链日志的 peer={channel_peer!r}，期望 "
                f"IPv6 回环 {_IPV6_LOOPBACK_PREFIX}{relay_port}"
            )
        if not _is_ipv6_loopback_peer(channel_peer):
            raise ScenarioFailed(f"屏幕 UDP 建链地址不是 IPv6 回环: {channel_peer!r}")

        probe = StatsProbe(log_dir, _LOG_PREFIX, agent_id)
        try:
            first = probe.wait_first(_FIRST_STATS_TIMEOUT_SECS)
        except TimeoutError as exc:
            raise ScenarioFailed(f"屏幕流已建链但没出统计: {exc}") from exc

        baseline = probe.sample(_BASELINE_SECS)
        if len(baseline) < _MIN_BASELINE_ROWS:
            raise ScenarioFailed(
                f"基线窗口只采到 {len(baseline)} 条统计，至少需要 {_MIN_BASELINE_ROWS} 条"
            )
        for prev, cur in zip(baseline, baseline[1:]):
            if cur["stored"] <= prev["stored"]:
                raise ScenarioFailed(
                    f"基线 stored 未递增: {prev['stored']} -> {cur['stored']}"
                )
        baseline_fps = baseline[-1]["fps"]
        if baseline_fps < _MIN_BASELINE_FPS:
            raise ScenarioFailed(f"基线 fps={baseline_fps:.2f} < {_MIN_BASELINE_FPS}")
        if relay.forwarded_from_agent <= 0 or relay.forwarded_to_agent <= 0:
            raise ScenarioFailed(
                f"IPv6 中继没有双向转发: agent->app={relay.forwarded_from_agent} "
                f"app->agent={relay.forwarded_to_agent}"
            )
        agent_addr = relay.agent_addr
        if agent_addr is None or agent_addr[0] != _LOCAL_HOST:
            raise ScenarioFailed(f"中继看到的 agent 源地址不是 IPv6 回环: {agent_addr!r}")
        agent_log = tail_text(agent_stdout, max_lines=400)
        if f"{_IPV6_LOOPBACK_PREFIX}{relay_port}" not in agent_log:
            raise ScenarioFailed(
                f"Specter 日志未出现 IPv6 目标 {_IPV6_LOOPBACK_PREFIX}{relay_port}"
            )
        if (app_exit := app_proc.poll()) is not None:
            raise ScenarioFailed(f"应用在验证后退岀，退出码 {app_exit}")
        if (agent_exit := agent_proc.poll()) is not None:
            raise ScenarioFailed(f"Specter 在验证后退岀，退出码 {agent_exit}")

        print(
            f"  listener [{_LOCAL_HOST}]:{listener_port} ESTABLISHED={established}，"
            f"ts_agents={agent_rows}，agent_id={demon_id}，channel_peer={channel_peer}，"
            f"首条 stored={first['stored']}，基线 fps={baseline_fps:.2f} "
            f"行数={len(baseline)}，中继转发 agent->app={relay.forwarded_from_agent} "
            f"app->agent={relay.forwarded_to_agent}，agent 源地址={agent_addr}"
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
