"""场景 38：真实 WebView 屏幕页端到端验证（WebCodecs 解码 + WebGL 上屏）。

通过 WebView2 CDP 打开 SmartLink 主窗口，右键 agent 行进入「桌面管理」，
验证：
1. 屏幕页实际挂载 canvas，WebCodecs 解码配置携带 BT.709 limited 色彩空间；
2. 解码帧被提交并在 canvas 上绘制（WebGL 或 2D）；
3. 状态栏显示 H.264 / fps / 首帧耗时，页面无未捕获异常；
4. 保存一张 WebView 截图到本次 run 目录供人工复核。

不依赖额外 HTTP/WebSocket 控制面；动态桌面窗口由本场景临时拉起并在结束时回收。
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

from lib import ScenarioSkipped
from lib.agent_checkin import (
    build_callback_url,
    build_specter_command,
    resolve_specter_exe,
    wait_for_agent_row,
    wait_for_established,
)
from lib.app_boot import (
    SINGLE_INSTANCE_PORT,
    count_established,
    database_path_for,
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
from lib.kcp_download import (
    new_agent_id_for_host,
    read_agent_ids_for_host,
    read_public_key_from_db,
    read_public_key_from_logs,
)
from lib.wait import ScenarioFailed

DESCRIPTION = "真实 WebView 屏幕页 WebCodecs/WebGL 端到端验证"
WINDOWS_REQUIRED = True

_CDP_PORT = 9333
_LOCAL_HOST = "127.0.0.1"
_LOG_DIR_NAME = "logs"
_LOG_PREFIX = "master-webview"
_BOOT_PREFIX = "webview-bootstrap"
_TEMP_PROFILE_NAME = "profile.yaotl"
_APP_STDOUT_NAME = "app-stdout.log"
_AGENT_STDOUT_NAME = "specter-stdout.log"
_BOOTSTRAP_STDOUT_NAME = "bootstrap-stdout.log"
_SHOT_NAME = "webview_screen_e2e.png"
_KILL_TIMEOUT_SECS = 15.0
_MIN_BOOT_TIMEOUT_SECS = 60.0
_LOG_GRACE_SECS = 30.0
_CDP_READY_TIMEOUT_SECS = 60.0
_NODE_TIMEOUT_SECS = 120.0
_HELPER_WARMUP_SECS = 5.0
_CDP_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "screen_webview_cdp.mjs"
_HELPER_SCRIPT = Path(__file__).resolve().parent.parent / "lib" / "dxgi_dynamic_window.ps1"


def _specter_env() -> dict[str, str]:
    """脱掉宿主机 RUST_LOG 残留，固定保留 agent 调试日志。"""
    env = dict(os.environ)
    env.pop("RUST_LOG", None)
    env["RUST_LOG"] = "specter=info,specter::agent=debug"
    return env


def _kill_stale_specter() -> None:
    """清理上一轮残留 Specter，避免单例互斥导致新进程静默退出。"""
    try:
        subprocess.run(
            ["taskkill", "/F", "/IM", "specter.exe"],
            capture_output=True,
            text=True,
            timeout=_KILL_TIMEOUT_SECS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        pass


def _tail(path: Path, lines: int = 60) -> str:
    """取日志尾部，限制行数避免把失败信息撑爆。"""
    try:
        return "\n".join(path.read_text(encoding="utf-8", errors="replace").splitlines()[-lines:])
    except OSError:
        return ""


def run(ctx) -> None:
    """拉起应用与 Specter，在真实 WebView 里打开屏幕页并校验渲染。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("WebView2/Specter 是 Windows 能力，非 Windows 主机跳过")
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
    node_exe = shutil.which("node") or r"C:\Program Files\nodejs\node.exe"
    if not Path(node_exe).is_file():
        raise ScenarioSkipped("未找到 Node.js，无法执行 WebView CDP 脚本")
    powershell = shutil.which("powershell") or shutil.which("powershell.exe") or "powershell.exe"

    run_dir = Path(ctx.run_dir)
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    log_dir = run_dir / _LOG_DIR_NAME
    log_dir.mkdir(parents=True, exist_ok=True)
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    temp_profile.write_text(
        inject_logging_block(source_text, str(log_dir), _LOG_PREFIX, log_format="Json"),
        encoding="utf-8",
        newline="\n",
    )

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    database_timeout = boot_timeout + _LOG_GRACE_SECS
    app_stdout = run_dir / _APP_STDOUT_NAME
    agent_stdout = run_dir / _AGENT_STDOUT_NAME
    bootstrap_stdout = run_dir / _BOOTSTRAP_STDOUT_NAME
    db_path = database_path_for(run_dir)
    app_proc = agent_proc = helper_proc = None
    cdp_output = ""
    try:
        _kill_stale_specter()
        # ---- 第一段：bootstrap 建库 ----
        bootstrap_since = time.time()
        with bootstrap_stdout.open("w", encoding="utf-8", newline="\n") as out:
            app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=out,
                extra_env={
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _BOOT_PREFIX,
                },
            )
            wait_for_log_line(
                log_dir,
                _BOOT_PREFIX,
                "SmartLink 单进程核心已启动",
                since=bootstrap_since,
                timeout=database_timeout,
            )
            wait_for_database(run_dir, timeout=database_timeout)
        stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))
        app_proc = None

        # ---- 第二段：seed 非 legacy listener，带 CDP 正式启动 ----
        seed_listener_row(
            db_path,
            name="default",
            bind_port=listener_port,
            callback_host=_LOCAL_HOST,
            legacy_mode=False,
        )
        since = time.time()
        with app_stdout.open("w", encoding="utf-8", newline="\n") as out:
            app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=out,
                extra_env={
                    **webview_debug_env(_CDP_PORT),
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _LOG_PREFIX,
                },
            )
            wait_for_port_or_exit(app_proc, "127.0.0.1", listener_port, timeout=boot_timeout)
        wait_for_log_line(
            log_dir,
            _LOG_PREFIX,
            "listener started",
            since=since,
            timeout=boot_timeout + _LOG_GRACE_SECS,
        )
        wait_for_port_or_exit(app_proc, "127.0.0.1", _CDP_PORT, timeout=_CDP_READY_TIMEOUT_SECS)

        public_key = read_public_key_from_logs(
            log_dir, _LOG_PREFIX, since, timeout=10.0
        ) or read_public_key_from_db(db_path, "default")
        if not public_key:
            raise ScenarioFailed("日志与 ts_listener_keypairs 都没有取到 listener 公钥")

        known_agent_ids = set(read_agent_ids_for_host(db_path, _LOCAL_HOST))
        command = build_specter_command(
            specter_exe,
            build_callback_url(_LOCAL_HOST, listener_port),
            listener_pub_key=public_key,
        )
        with agent_stdout.open("w", encoding="utf-8", newline="\n") as agent_out:
            agent_proc = subprocess.Popen(
                command,
                cwd=str(run_dir),
                env=_specter_env(),
                stdout=agent_out,
                stderr=subprocess.STDOUT,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )

        def _guard() -> None:
            exit_code = agent_proc.poll()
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
            timeout=max(deadline - time.monotonic(), 5.0),
            counter=lambda path: (
                _guard(),
                len(set(read_agent_ids_for_host(path, _LOCAL_HOST)) - known_agent_ids),
            )[1],
        )
        agent_id = new_agent_id_for_host(db_path, _LOCAL_HOST, known_agent_ids)
        demon_id = f"{agent_id:08X}"

        # 外部动态窗口：WebView 页面在后台/被遮挡时可能被节流，必须让桌面
        # 本身有持续像素变化，DXGI Desktop Duplication 才会稳定返回新帧。
        helper_proc = subprocess.Popen(
            [
                powershell,
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                str(_HELPER_SCRIPT),
            ],
            cwd=str(run_dir),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        time.sleep(_HELPER_WARMUP_SECS)
        wake_desktop()

        shot_path = run_dir / _SHOT_NAME
        env = dict(os.environ)
        env["SMARTLINK_CDP_PORT"] = str(_CDP_PORT)
        env["SMARTLINK_AGENT_ID"] = demon_id
        env["SMARTLINK_WEBVIEW_SHOT"] = str(shot_path)
        cdp = subprocess.run(
            [node_exe, str(_CDP_SCRIPT)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=_NODE_TIMEOUT_SECS,
            env=env,
        )
        cdp_output = (cdp.stdout or "").strip()
        (run_dir / "webview_cdp_result.json").write_text(cdp_output, encoding="utf-8")
        if cdp.stderr:
            print(cdp.stderr.strip(), flush=True)
        if cdp.returncode != 0:
            raise ScenarioFailed(
                f"WebView CDP 脚本失败，退出码 {cdp.returncode}：{cdp_output[-800:]}"
            )
        try:
            payload = json.loads(cdp_output)
        except json.JSONDecodeError as exc:
            raise ScenarioFailed(f"CDP 输出不是合法 JSON：{cdp_output[-800:]}") from exc
        if not payload.get("ok"):
            raise ScenarioFailed(f"WebView 屏幕页校验未通过：{json.dumps(payload, ensure_ascii=False)}")

        final = payload.get("final") or {}
        reopen = payload.get("reopen") or {}
        status_text = str(final.get("statusText") or "")
        # 二次打开应命中 30 秒管线保温：agent 日志必须出现暂停与恢复两条记录。
        agent_log = _tail(agent_stdout, lines=400)
        if "屏幕流已暂停（管线进入保温态）" not in agent_log:
            raise ScenarioFailed("关闭屏幕标签后未观察到 agent 管线进入保温态")
        if "屏幕流从保温态恢复推流" not in agent_log:
            raise ScenarioFailed("重新打开屏幕标签后未观察到 agent 从保温态恢复")
        print(
            f"  agent_id={demon_id} 首帧={final.get('firstFrameMs')}ms "
            f"二次首帧={reopen.get('firstFrameMs')}ms "
            f"提交帧={final.get('framesSubmitted')} 绘制={final.get('glDraws', 0) + final.get('draw2d', 0)} "
            f"截图={'yes' if (payload.get('panels') or {}).get('shotSaved') else 'no'} "
            f"状态={status_text[:120]}",
            flush=True,
        )
        if not shot_path.is_file():
            raise ScenarioFailed(f"WebView 截图未生成：{shot_path}")
    except Exception as exc:
        lines = [str(exc)]
        if cdp_output:
            lines.extend(["--- CDP 输出 ---", cdp_output[-1500:]])
        for path in (agent_stdout, app_stdout):
            if path.is_file():
                lines.extend([f"--- {path.name} 尾部 ---", _tail(path)])
        for log_file in sorted(log_dir.glob(f"{_LOG_PREFIX}*.log"))[-1:]:
            lines.extend([f"--- {log_file.name} 尾部 ---", _tail(log_file)])
        raise ScenarioFailed("\n".join(lines)) from exc
    finally:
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
