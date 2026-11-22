"""场景 35：ECDH 会话下 KCP 2515 下载落库。

链路：非 legacy listener 建立 ECDH → CDP 下发屏幕流（2590）注册 UDP 数据面
→ CDP 下发下载 → 字节经 KCP 2515 派发 → ts_loot 落盘且 SHA-256 与源一致。

判定：落盘哈希一致；ts_transfers 为 success、transferred_bytes=524288、
error 为空、task_id 非空；2515 派发 ≥5 条且合计字节在 [524288, 532480]；
无 KCP 异常串；Specter 未回落 HTTP（NoSession）。

跳过：非 Windows / 无 exe 或 run_dir / 50199 被占 / 无 Specter 产物 /
agents.available 无 specter / 无 node。

为什么先下发屏幕流：KCP 2515 挂在屏幕 UDP 数据面上，屏幕条目未注册时下载
只会回落 HTTP。两次 CDP 间隔必须小于 60 秒，否则 Tauri 命令窗口过期。

与场景 31 的差异：listener 走 legacy_mode=False，Specter 带
--listener-pub-key；LegacyMode 只适用于 Demon 兼容头，ECDH 需双方同钥。
"""

from __future__ import annotations

import hashlib, os, shutil, subprocess, sys, time
from pathlib import Path

from lib import ScenarioSkipped
from lib.agent_checkin import (build_callback_url, build_specter_command,
    resolve_specter_exe, tail_text, wait_for_agent_row, wait_for_established)
from lib.app_boot import (SINGLE_INSTANCE_PORT, count_established,
    database_path_for, find_new_log_files, inject_logging_block,
    parse_profile_listener_port, port_in_use, seed_listener_row, start_app,
    stop_process, wait_for_database, wait_for_log_line,
    wait_for_port_or_exit, webview_debug_env)
from lib.kcp_download import (assert_no_kcp_anomalies, count_kcp_2515,
    invoke_cdp_helper, new_agent_id_for_host, read_agent_ids_for_host,
    read_public_key_from_db, read_public_key_from_logs, read_transfer_row,
    wait_for_download_loot)
from lib.wait import ScenarioFailed

DESCRIPTION = "ECDH 会话下 KCP 2515 下载落库"
WINDOWS_REQUIRED = True

#: 启动等待下限、日志宽限、落库下限（秒）。
_MIN_BOOT_TIMEOUT_SECS, _LOG_GRACE_SECS, _MIN_AGENT_ROW_TIMEOUT_SECS = 60.0, 30.0, 5.0
#: 下载 / KCP 建链整体预算、单次 CDP 上限、等 CDP 端口就绪上限（秒）。
_LOOT_TIMEOUT_SECS, _CDP_TIMEOUT_SECS, _CDP_READY_TIMEOUT_SECS = 90.0, 120.0, 60.0
#: 本机 Specter 的回连源地址（外部地址列落 127.0.0.1）。
_LOCAL_HOST = "127.0.0.1"
#: WebView2 调试端口，必须与 extra_env 一致。
_CDP_PORT = 9333
#: action=1(START)、port=0x0A29(2601 大端)、host_len=9、host=127.0.0.1。
_SCREEN_PAYLOAD = "AQopCTEyNy4wLjAuMQ=="
#: 源文件 512 KB，逐字节 i%251；允许 2515 合计字节上浮 8 KB。
_SOURCE_SIZE, _SOURCE_MOD, _KCP_OVERHEAD_LIMIT = 524_288, 251, 8_192
#: 2515 最少派发条数；正常分片远多于此。
_MIN_KCP_DISPATCH = 5

_TEMP_PROFILE_NAME, _LOG_DIR_NAME, _LOG_PREFIX = "profile.yaotl", "logs", "master-download"
_BOOTSTRAP_LOG_PREFIX, _BOOT_READY_LINE = "download-bootstrap", "SmartLink 单进程核心已启动"
_LISTENER_READY_LINE, _SCREEN_CHANNEL_LINE = "listener started", "screen udp channel established"
_KCP_SESSION_LINE, _SEEDED_LISTENER_NAME = "kcp lane session established", "default"
_SOURCE_NAME, _APP_STDOUT_NAME = "source_512k.bin", "app-stdout.log"
_AGENT_STDOUT_NAME, _BOOTSTRAP_STDOUT_NAME = "specter-stdout.log", "bootstrap-stdout.log"
_SPECTER_IMAGE, _KILL_TIMEOUT_SECS, _NO_SESSION_MARKER = "specter.exe", 15.0, "NoSession"
_CDP_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "invoke_cdp.mjs"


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


def _resolve_loot_path(storage_path, run_dir: Path) -> Path:
    """storage_path 可能相对 run_dir，先判绝对路径再拼。"""
    path = Path(str(storage_path))
    return path if path.is_absolute() else run_dir / path


def _wait_transfer_success(db_path, agent_id: int, timeout: float = 10.0) -> dict | None:
    """等 ts_transfers 出现 success 终态；超时返回最后一次读到的行。"""
    deadline = time.monotonic() + timeout
    while True:
        row = read_transfer_row(db_path, agent_id)
        if row is not None and row.get("status") == "success":
            return row
        if time.monotonic() >= deadline:
            return row
        time.sleep(0.2)


def _describe_failure(exc, *, agent_stdout, log_dir, since, app_proc, agent_proc) -> str:
    """把异常与两侧现场拼成一条可复制的失败信息。"""
    lines = [
        str(exc),
        f"应用退出码: {app_proc.poll() if app_proc is not None else '未启动'}",
        f"Specter 退出码: {agent_proc.poll() if agent_proc is not None else '未启动'}",
    ]
    agent_tail = tail_text(agent_stdout)
    if agent_tail:
        lines.extend(["--- Specter stdout 尾部 ---", agent_tail])
    app_logs = find_new_log_files(log_dir, _LOG_PREFIX, since)
    if app_logs:
        app_tail = tail_text(app_logs[-1])
        if app_tail:
            lines.extend([f"--- {app_logs[-1].name} 尾部 ---", app_tail])
    return "\n".join(lines)


def run(ctx) -> None:
    """两段式起应用，接 Specter，下发屏幕流与下载并核对落库。"""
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
    node_exe = shutil.which("node")
    if node_exe is None:
        raise ScenarioSkipped("PATH 里没有 node，无法通过 CDP 下发命令")
    if not _CDP_SCRIPT.is_file():
        raise ScenarioFailed(f"CDP 辅助脚本不存在: {_CDP_SCRIPT}")

    run_dir = Path(ctx.run_dir)
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    log_dir = run_dir / _LOG_DIR_NAME
    log_dir.mkdir(parents=True, exist_ok=True)
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    # JSON 日志是公钥主取路（fields.public_key）；只改临时副本。
    injected = inject_logging_block(source_text, str(log_dir), _LOG_PREFIX, log_format="Json")
    temp_profile.write_text(injected, encoding="utf-8", newline="\n")

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    database_timeout = boot_timeout + _LOG_GRACE_SECS
    app_stdout, agent_stdout = run_dir / _APP_STDOUT_NAME, run_dir / _AGENT_STDOUT_NAME
    bootstrap_stdout = run_dir / _BOOTSTRAP_STDOUT_NAME
    db_path = database_path_for(run_dir)
    app_proc = agent_proc = None
    since = time.time()
    try:
        _kill_stale_specter()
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
            callback_host="127.0.0.1", legacy_mode=False,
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
            specter_exe, build_callback_url("127.0.0.1", listener_port),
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
        # （common/src/domain/agents.rs:224），十进制会被当 hex 读错。
        demon_id = f"{agent_id:08X}"

        source_path = run_dir / _SOURCE_NAME
        source_path.write_bytes(bytes(i % _SOURCE_MOD for i in range(_SOURCE_SIZE)))
        source_sha = hashlib.sha256(source_path.read_bytes()).hexdigest()

        # 第一次 CDP：下发屏幕流，注册 KCP 2515 依赖的 UDP 数据面。
        screen_since = time.time()
        invoke_cdp_helper(
            node_exe, _CDP_SCRIPT, agent_id=demon_id, remote_path=str(source_path),
            payload_b64=_SCREEN_PAYLOAD, cdp_port=_CDP_PORT, mode="start",
            timeout=_CDP_TIMEOUT_SECS,
        )
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _SCREEN_CHANNEL_LINE, since=screen_since,
            timeout=_LOOT_TIMEOUT_SECS,
        )

        # 第二次 CDP：下发下载；两次间隔必须小于 60 秒命令窗口。
        download_since = time.time()
        invoke_cdp_helper(
            node_exe, _CDP_SCRIPT, agent_id=demon_id, remote_path=str(source_path),
            payload_b64=_SCREEN_PAYLOAD, cdp_port=_CDP_PORT, mode="download",
            timeout=_CDP_TIMEOUT_SECS,
        )
        # KCP 会话由首条 2515 数据报触发（screen_udp.rs:625），只能在下载后等。
        wait_for_log_line(
            log_dir, _LOG_PREFIX, _KCP_SESSION_LINE, since=download_since,
            timeout=_LOOT_TIMEOUT_SECS,
        )
        loot = wait_for_download_loot(db_path, agent_id, timeout=_LOOT_TIMEOUT_SECS)
        loot_path = _resolve_loot_path(loot["storage_path"], run_dir)
        if not loot_path.is_file():
            raise ScenarioFailed(f"ts_loot 指向的文件不存在: {loot_path}")
        loot_sha = hashlib.sha256(loot_path.read_bytes()).hexdigest()
        if loot_sha != source_sha:
            raise ScenarioFailed(f"落盘哈希不一致：源 {source_sha}，落盘 {loot_sha}")
        if int(loot["size_bytes"]) != _SOURCE_SIZE:
            raise ScenarioFailed(f"ts_loot.size_bytes={loot['size_bytes']}，期望 {_SOURCE_SIZE}")

        transfer = _wait_transfer_success(db_path, agent_id)
        if transfer is None or transfer.get("status") != "success":
            raise ScenarioFailed(
                f"ts_transfers 未成功: status={transfer and transfer.get('status')!r} "
                f"error={transfer and transfer.get('error')!r}"
            )
        if int(transfer.get("transferred_bytes") or 0) != _SOURCE_SIZE:
            raise ScenarioFailed(
                f"transferred_bytes={transfer.get('transferred_bytes')}，期望 {_SOURCE_SIZE}"
            )
        if transfer.get("error") is not None:
            raise ScenarioFailed(f"ts_transfers.error 非空: {transfer.get('error')!r}")
        if not str(transfer.get("task_id") or "").strip():
            raise ScenarioFailed("ts_transfers.task_id 为空")

        log_lines = [
            line
            for path in find_new_log_files(log_dir, _LOG_PREFIX, since)
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines()
        ]
        assert_no_kcp_anomalies(log_lines)
        dispatch_count, total_bytes = count_kcp_2515(log_lines)
        if dispatch_count < _MIN_KCP_DISPATCH:
            raise ScenarioFailed(
                f"2515 派发条数 {dispatch_count} < {_MIN_KCP_DISPATCH}，下载可能没走 KCP"
            )
        if not (_SOURCE_SIZE <= total_bytes <= _SOURCE_SIZE + _KCP_OVERHEAD_LIMIT):
            raise ScenarioFailed(
                f"2515 合计字节 {total_bytes} 不在 "
                f"[{_SOURCE_SIZE}, {_SOURCE_SIZE + _KCP_OVERHEAD_LIMIT}] 内"
            )
        if _NO_SESSION_MARKER in agent_stdout.read_text(encoding="utf-8", errors="replace"):
            raise ScenarioFailed("Specter 日志出现 NoSession，下载回落到 HTTP 而非 KCP")

        print(
            f"  listener {listener_port} ESTABLISHED={established}，ts_agents={agent_rows}，"
            f"agent_id={demon_id}，2515 派发 {dispatch_count} 条 / {total_bytes} 字节，"
            f"源 SHA-256={source_sha}，落盘={loot_path}"
        )
    except Exception as exc:
        raise ScenarioFailed(
            _describe_failure(
                exc, agent_stdout=agent_stdout, log_dir=log_dir,
                since=since, app_proc=app_proc, agent_proc=agent_proc,
            )
        ) from exc
    finally:
        if agent_proc is not None:
            stop_process(agent_proc)
        if app_proc is not None:
            stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))