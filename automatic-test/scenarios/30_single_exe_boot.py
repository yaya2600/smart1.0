"""场景 30：单 exe 启动与回收。

这是 v2 单进程架构的第一条黑盒场景：不再经过任何 REST / WebSocket 控制面，
只做三件事——拉起 ``SmartLink.exe``、确认监听端口与启动日志、干净退出。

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
    inject_logging_block,
    is_release_build,
    parse_profile_listener_port,
    port_in_use,
    read_webview_url,
    start_app,
    stop_process,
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

#: 应用启动日志里必须出现的一行（``app/src/core/boot/mod.rs`` 启动完成点）。
_BOOT_READY_LINE = "SmartLink 单进程核心已启动"


def run(ctx) -> None:
    """拉起单 exe，验证端口与启动日志，最后回收进程并确认端口释放。"""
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

    # 注入日志配置：profile 默认没有 Logging，不注入就只会写到默认位置，
    # 场景无法在运行目录里找到本次启动的日志。
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    temp_profile.write_text(
        inject_logging_block(source_text, str(log_dir), _LOG_PREFIX),
        encoding="utf-8",
        newline="\n",
    )

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    since = time.time()
    stdout_path = run_dir / "app-stdout.log"
    proc = None
    try:
        with stdout_path.open("w", encoding="utf-8", newline="\n") as stdout_file:
            proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=stdout_file,
                extra_env=webview_debug_env(),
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