"""场景 30：单 exe 启动与回收。

这是 v2 单进程架构的第一条黑盒场景：不再经过任何 REST / WebSocket 控制面，
只做三件事——拉起 ``SmartLink.exe``、确认监听端口与启动日志、干净退出。

v2 不再从 profile 读 listener，而是启动时把数据库里状态为 created 的行拉起来；
所以本场景分两段：先跑一次 bootstrap 让迁移把库建出来，再往库里 seed 一条
listener，然后正式启动验证 19200 端口与启动日志。

判定：
- 50199 已被占用（另一个实例在跑）→ 跳过，不误杀别人的进程；
- 进程提前退出 / 端口或日志超时 → 失败，并带上退出码与日志扫描结果；
- 正常启动且退出后端口释放 → 通过，日志路径写回 ``ctx.env["app"]`` 供
  失败诊断复用。
"""

from __future__ import annotations

import time
from pathlib import Path

from lib import ScenarioSkipped
from lib.app_boot import (
    SINGLE_INSTANCE_PORT,
    WEBVIEW_DEBUG_PORT,
    assert_custom_protocol_url,
    database_path_for,
    inject_logging_block,
    is_release_build,
    parse_profile_listener_port,
    port_in_use,
    read_webview_url,
    seed_listener_row,
    start_app,
    stop_process,
    wait_for_database,
    wait_for_log_line,
    wait_for_port_or_exit,
    webview_debug_env,
)
from lib.wait import ScenarioFailed

DESCRIPTION = "单 exe 启动与回收"

#: 启动等待的下限（秒）。profile 里的 listener_startup 默认 5 秒，对 Tauri 壳
#: 首次冷启动（WebView 初始化 + 配置加载 + DB 迁移）偏紧，这里给一个地板值。
_MIN_BOOT_TIMEOUT_SECS = 60.0

#: 端口就绪之后再等启动日志的额外预算（秒）。日志是同一进程异步刷盘的，
#: 给一段余量避免“端口开了但日志还在缓冲”的假失败。
_LOG_GRACE_SECS = 30.0

#: 临时 profile 文件名；放在本次运行目录里，失败时可整套打包带走。
_TEMP_PROFILE_NAME = "profile.yaotl"

#: 日志目录名与日志前缀；前缀同时用于从目录里筛出本次运行的文件。
_LOG_DIR_NAME = "logs"
_LOG_PREFIX = "master-smoke"
#: bootstrap 段（只为建库）的日志前缀，与正式段区分，避免筛错文件。
_BOOTSTRAP_LOG_PREFIX = "smoke-bootstrap"

#: 两段式启动的两份 stdout 文件名。
_APP_STDOUT_NAME = "app-stdout.log"
_BOOTSTRAP_STDOUT_NAME = "bootstrap-stdout.log"

#: seed 进数据库的 listener 名；名字只用于日志与状态表，唯一即可。
_SEEDED_LISTENER_NAME = "default"

#: 应用启动日志里必须出现的一行（``app/src/core/boot/mod.rs`` 启动完成点）。
_BOOT_READY_LINE = "SmartLink 单进程核心已启动"


def run(ctx) -> None:
    """两段式拉起单 exe：bootstrap 建库 → seed listener → 正式启动并校验。"""
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile，跳过单 exe 场景")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化，跳过单 exe 场景")

    run_dir = Path(ctx.run_dir)
    if port_in_use(SINGLE_INSTANCE_PORT):
        raise ScenarioSkipped(
            f"端口 {SINGLE_INSTANCE_PORT} 已被占用，可能已有 SmartLink 实例在运行"
        )

    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    log_dir = run_dir / _LOG_DIR_NAME
    log_dir.mkdir(parents=True, exist_ok=True)

    # 临时 profile 仍照写并注入 Logging 块，但要注意：v2 已不消费 profile 的
    # Logging / Listeners 段。日志真实生效点是 SMARTLINK_LOG_DIR /
    # SMARTLINK_LOG_PREFIX 环境变量；listener 真实生效点是下面 seed 进数据库的行。
    # 保留注入只是让临时 profile 在 v1 兼容路径上也能直接复用。
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    temp_profile.write_text(
        inject_logging_block(source_text, str(log_dir), _LOG_PREFIX),
        encoding="utf-8",
        newline="\n",
    )

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    database_timeout = boot_timeout + _LOG_GRACE_SECS
    proc = None
    try:
        # ---- 第一段：bootstrap，只为让迁移把数据库建出来 ----
        # 这一段库里还没有 listener，preflight 会走“零 listener 只告警”的路径，
        # 所以不等 19200 端口，只等启动完成行与库文件（含 ts_listeners 建表）。
        bootstrap_since = time.time()
        bootstrap_stdout = run_dir / _BOOTSTRAP_STDOUT_NAME
        with bootstrap_stdout.open("w", encoding="utf-8", newline="\n") as stdout_file:
            proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=stdout_file,
                extra_env={
                    **webview_debug_env(),
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _BOOTSTRAP_LOG_PREFIX,
                },
            )
            wait_for_log_line(
                log_dir,
                _BOOTSTRAP_LOG_PREFIX,
                _BOOT_READY_LINE,
                since=bootstrap_since,
                timeout=database_timeout,
            )
            wait_for_database(run_dir, timeout=database_timeout)
        # 一并等 9333 释放：否则正式段读到的可能是上一段的旧页面目标。
        stop_process(
            proc,
            ports=(listener_port, SINGLE_INSTANCE_PORT, WEBVIEW_DEBUG_PORT),
        )
        proc = None

        # ---- 第二段：seed 一条 created listener，正式启动 ----
        seed_listener_row(
            database_path_for(run_dir),
            name=_SEEDED_LISTENER_NAME,
            bind_port=listener_port,
            callback_host="127.0.0.1",
        )

        since = time.time()
        stdout_path = run_dir / _APP_STDOUT_NAME
        with stdout_path.open("w", encoding="utf-8", newline="\n") as stdout_file:
            proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=stdout_file,
                extra_env={
                    **webview_debug_env(),
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _LOG_PREFIX,
                },
            )
            wait_for_port_or_exit(
                proc, "127.0.0.1", listener_port, timeout=boot_timeout
            )
        log_path = wait_for_log_line(
            log_dir,
            _LOG_PREFIX,
            _BOOT_READY_LINE,
            since=since,
            timeout=boot_timeout + _LOG_GRACE_SECS,
        )

        # release 产物必须由内嵌资源加载。缺 custom-protocol 的构建同样能起进程、
        # 照样监听端口、日志也正常，只有窗口去连 devUrl 并白屏；这条运行期 URL
        # 断言是唯一能把它抓出来的检查。debug 构建按设计加载 devUrl，跳过。
        if is_release_build(ctx.app.exe_path):
            try:
                page_url = read_webview_url(WEBVIEW_DEBUG_PORT)
            except ScenarioFailed as exc:
                raise ScenarioSkipped(
                    f"WebView2 调试端口不可用，跳过 custom-protocol 校验: {exc}"
                ) from exc
            assert_custom_protocol_url(page_url)
            print(f"  WebView2 页面: {page_url}")
        else:
            print("  调试产物按设计加载 devUrl，跳过 custom-protocol 校验")
    finally:
        if proc is not None:
            stop_process(proc, ports=(listener_port, SINGLE_INSTANCE_PORT))

    # 诊断层按这个键去读应用日志；只在真正拿到日志后回填，避免指向不存在的文件。
    ctx.env.setdefault("app", {})["log_file"] = str(log_path)
    print(f"  启动日志: {log_path}")
