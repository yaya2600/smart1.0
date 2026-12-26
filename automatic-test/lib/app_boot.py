"""
lib/app_boot.py — 单 exe 黑盒启动夹具。

P6d 之后仓库只产出一个 SmartLink.exe：Tauri 壳、业务 core 与传输 edge 同进程，
没有独立 teamserver 进程，也没有 REST / WebSocket 控制面。端到端验证因此只能
黑盒地做三件事：

1. 用临时 profile 启动 exe（日志落进本次 run 目录，不污染仓库的 profiles/）；
2. 等 listener 端口打开、等日志里的启动成功行出现；
3. 回收进程并确认端口释放。

本模块只依赖标准库，便于在没有 GUI 会话的机器上直接单测。
"""

from __future__ import annotations

import http.client
import json
import os
import re
import socket
import sqlite3
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

from .wait import ScenarioFailed, TimeoutError

# 单实例锁端口，出处 master/src-tauri/src/lib.rs 的 SINGLE_INSTANCE_PORT。
# 进程存活期间该端口保持监听；探测一律用 bind 而不是 connect，bind 失败就说明
# 确实有进程占着，不会把连得上但服务没就绪误判成可用。
SINGLE_INSTANCE_PORT = 50199

# WebView2 调试端口：与 master/src-tauri/src/lib.rs 的 DEBUG_PORT 保持一致。
# debug 构建会自动注入该端口；release 构建不带调试入口，需经环境变量显式开启。
WEBVIEW_DEBUG_PORT = 9333

# 环境变量名：自定义 WebView2 附加浏览器参数（出处 master/src-tauri/src/lib.rs）。
ENV_WEBVIEW2_EXTRA_ARGS = "SMARTLINK_WEBVIEW_EXTRA_ARGS"

# wry 0.55.1 的默认附加参数（出处 master/src-tauri/src/lib.rs 的同名常量）。
# 一旦自行传 additional_browser_args，wry 的默认值会被整体覆盖，必须原样带上。
WEBVIEW2_DEFAULT_ARGS = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection"

# CDP（Chrome DevTools Protocol）目标列表接口。WebView2 与 Chrome 一致，
# GET /json 返回当前所有调试目标，主页面条目的 type 为 "page"。
_CDP_TARGETS_PATH = "/json"

# CDP 单次请求超时（秒）：端口没开时连接会立刻被拒，这里只兜底半开连接。
_CDP_REQUEST_TIMEOUT_SECS = 2.0

# CDP 轮询间隔与总预算（秒）：窗口创建后 WebView2 才开始监听调试端口，
# 且首帧先停在 about:blank，必须轮询到真正的页面地址。
_CDP_POLL_INTERVAL_SECS = 0.25
_CDP_TIMEOUT_SECS = 20.0

# 首帧占位地址：WebView2 初始化时页面暂时是 about:blank，不能当成加载结果。
_BLANK_PAGE_URL = "about:blank"

# devUrl 判别标记：取自 master/src-tauri/tauri.conf.json 的 devUrl 端口。
DEV_URL_HOST_MARKER = "localhost:1420"

# custom-protocol 判别标记：Windows 上 Tauri 2 用 http://tauri.localhost/ 加载内嵌资源。
CUSTOM_PROTOCOL_HOST_MARKER = "tauri.localhost"

# 不走系统代理：调试端口在本机回环地址，而本仓构建常设 HTTP_PROXY，
# 走代理会把探测请求发给代理进程，造成“端口没开”的假失败。
_CDP_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))

# 等待端口与日志的轮询间隔（秒）。0.1 秒让失败用例尽快收敛，也不会打满 CPU。
_PORT_POLL_INTERVAL_SECS = 0.1

# 停止进程的总预算（秒）：先 terminate，超过这个时间再 kill。
_STOP_TIMEOUT_SECS = 20.0

# 等待端口释放的上限（秒）：进程退出后端口通常立刻可用，这里只做兜底。
_PORT_RELEASE_TIMEOUT_SECS = 10.0

# 日志文件 mtime 容差（秒）。Windows 文件时间戳精度、以及先建文件后写首行的
# 时序都可能让新日志 mtime 略早于记录的启动时刻，留 1 秒避免漏检。
_MTIME_SLACK_SECS = 1.0

# HCL 块头：标识符后面跟左花括号。前面不能接标识符字符，避免匹配到
# HttpListener 这类更长名字的尾巴。
_BLOCK_HEADER_TEMPLATE = r"(?<![A-Za-z0-9_]){name}\s*\{{"


def _mask_comments_and_strings(text: str) -> str:
    """把注释与字符串内容替换成空格，保持字符位置不变。

    为什么要遮罩：profile 里可能出现 ``# Teamserver {`` 之类的注释，也可能在
    字符串里出现花括号；直接正则匹配会误判块边界。遮罩后花括号只可能来自真正
    的结构，而字符索引仍可直接用于切原文（长度不变）。
    """
    masked = list(text)
    in_string = False
    in_comment = False
    escaped = False
    for index, char in enumerate(text):
        if in_comment:
            # 注释到行尾结束；换行本身保留，避免改变行结构。
            if char == "\n":
                in_comment = False
            else:
                masked[index] = " "
            continue
        if escaped:
            # 字符串内的转义字符连同被转义的内容一起遮掉。
            masked[index] = " "
            escaped = False
            continue
        if in_string:
            if char == "\\":
                masked[index] = " "
                escaped = True
                continue
            if char == '"':
                in_string = False
                # 引号本身保留，方便定位字段值边界。
                continue
            if char == "\n":
                # HCL 字符串不跨行；遇到未闭合引号时按行末复位，
                # 避免一个笔误吞掉后面整个文件的块结构。
                in_string = False
                continue
            masked[index] = " "
            continue
        if char == "#":
            in_comment = True
            masked[index] = " "
            continue
        if char == "/" and index + 1 < len(text) and text[index + 1] == "/":
            # yaotl 同时接受 C++ 风格行注释，这里一并遮掉。
            in_comment = True
            masked[index] = " "
            continue
        if char == '"':
            in_string = True
            continue
        # 其余字符（含花括号、标识符）原样保留。
    return "".join(masked)


def _strip_line_comment(line: str) -> str:
    """去掉一行末尾的 ``#`` 注释；引号内的 ``#`` 不算注释起点。"""
    in_string = False
    escaped = False
    for index, char in enumerate(line):
        if escaped:
            escaped = False
            continue
        if char == "\\" and in_string:
            escaped = True
            continue
        if char == '"':
            in_string = not in_string
            continue
        if char == "#" and not in_string:
            return line[:index]
    return line


def _block_body(text: str, name: str) -> str | None:
    """返回最外层 ``name { ... }`` 花括号内部的文本；找不到返回 None。

    只认“标识符形式的 name + 左花括号”，并跳过注释与字符串里的同名文本。
    匹配到开括号后用计数找配对的右花括号，嵌套块也一并包含在返回值里。
    """
    masked = _mask_comments_and_strings(text)
    pattern = re.compile(_BLOCK_HEADER_TEMPLATE.format(name=re.escape(name)))
    match = pattern.search(masked)
    if match is None:
        return None
    open_index = masked.find("{", match.start())
    if open_index < 0:
        return None
    depth = 0
    for index in range(open_index, len(masked)):
        char = masked[index]
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return text[open_index + 1 : index]
    # 右花括号缺失说明 profile 被截断，交给上层按“缺块”处理。
    return None


def _assignment_lines(body: str) -> list[str]:
    """把块体按行切开、去掉行内注释并过滤空行。

    行内注释里也可能出现 ``=``，先剥注释再判断，避免把注释当成赋值。
    """
    lines: list[str] = []
    for raw in body.splitlines():
        stripped = _strip_line_comment(raw).strip()
        if stripped:
            lines.append(stripped)
    return lines


def _assignment_value(body: str, key: str) -> str | None:
    """取 ``key = value`` 中的 value 原始文本（去掉行尾逗号与成对引号）。

    键允许写成裸标识符或双引号字符串；找不到返回 None。
    """
    pattern = re.compile(
        rf'^(?:"{re.escape(key)}"|{re.escape(key)})\s*=\s*(?P<value>.+)$'
    )
    for line in _assignment_lines(body):
        match = pattern.match(line)
        if match is None:
            continue
        value = match.group("value").strip()
        if value.endswith(","):
            value = value[:-1].strip()
        if len(value) >= 2 and value.startswith('"') and value.endswith('"'):
            return value[1:-1]
        return value
    return None


def _int_value(body: str, key: str) -> int | None:
    """把 ``key`` 的赋值解析成十进制整数；缺失或非法返回 None。"""
    raw = _assignment_value(body, key)
    if raw is None:
        return None
    try:
        return int(raw, 10)
    except ValueError:
        return None


def _string_value(body: str, key: str) -> str | None:
    """把 ``key`` 的赋值解析成字符串；值没加引号时按原样返回。"""
    return _assignment_value(body, key)


def parse_profile_listener_port(text: str) -> int:
    """从 profile 文本里读 ``Listeners.Http.PortBind``。

    只认这一段嵌套块：Listeners → Http → PortBind。任何一层缺失、值不是
    正整数都抛 ValueError，让场景带着明确原因跳过或失败，而不是连错端口。
    """
    listeners = _block_body(text, "Listeners")
    if listeners is None:
        raise ValueError("profile 缺少 Listeners 块")
    http = _block_body(listeners, "Http")
    if http is None:
        raise ValueError("profile 缺少 Listeners.Http 块")
    port = _int_value(http, "PortBind")
    if port is None:
        raise ValueError("profile 缺少 Listeners.Http.PortBind，或值不是整数")
    if not 1 <= port <= 65535:
        raise ValueError(f"Listeners.Http.PortBind 不是合法端口: {port}")
    return port


def parse_profile_logging(text: str) -> tuple[str, str, str] | None:
    """读 ``Teamserver.Logging`` 的 (Directory, Prefix, Rotation)。

    整块缺失返回 None；块存在但缺 Directory / Prefix 抛 ValueError。
    Rotation 在 Rust 侧是可选项（缺省 Never），这里同样缺省成 "Never"。
    """
    teamserver = _block_body(text, "Teamserver")
    if teamserver is None:
        return None
    logging_body = _block_body(teamserver, "Logging")
    if logging_body is None:
        return None
    directory = _string_value(logging_body, "Directory")
    prefix = _string_value(logging_body, "Prefix")
    if directory is None:
        raise ValueError("Teamserver.Logging 缺少 Directory")
    if prefix is None:
        raise ValueError("Teamserver.Logging 缺少 Prefix")
    rotation = _string_value(logging_body, "Rotation") or "Never"
    return directory, prefix, rotation

def _hcl_string(value: str) -> str:
    """把 Python 字符串转成 HCL 双引号字面量（转义反斜杠与双引号）。"""
    escaped = value.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def inject_logging_block(
    text: str,
    directory: str,
    prefix: str,
    *,
    level: str = "info",
    log_format: str = "Pretty",
) -> str:
    """在 ``Teamserver {`` 开头插入 Logging 块，返回新文本。

    为什么要插在 Teamserver 里而不是文件尾：Rust 侧把 Logging 解析成
    Teamserver 的子结构，放到顶层不会被读到。已经存在 Logging 块时抛
    ValueError（避免写出重复块让解析器报错）；没有 Teamserver 块同样抛错。

    Directory 统一转成正斜杠：profile 会被 Rust 的路径解析器读取，反斜杠在
    字符串里需要转义，写正斜杠可以少一层转义错误。

    ``log_format`` 默认 ``Pretty`` 保持人读习惯；需要结构化断言（例如从
    ``fields.public_key`` 取 ECDH 公钥）时传 ``Json``，日志每行就是一个
    JSON 对象。
    """
    teamserver_body = _block_body(text, "Teamserver")
    if teamserver_body is None:
        raise ValueError("profile 缺少 Teamserver 块，无法注入 Logging")
    if _block_body(teamserver_body, "Logging") is not None:
        raise ValueError("profile 已存在 Teamserver.Logging，拒绝重复注入")

    masked = _mask_comments_and_strings(text)
    match = re.search(_BLOCK_HEADER_TEMPLATE.format(name="Teamserver"), masked)
    if match is None:
        # 理论上与上面的 _block_body 结果一致，保留兜底分支让错误信息更直白。
        raise ValueError("profile 的 Teamserver 块头无法定位")
    open_index = masked.find("{", match.start())
    if open_index < 0:
        raise ValueError("profile 的 Teamserver 块头没有左花括号")

    directory_posix = Path(directory).as_posix()
    block = (
        "\n"
        "    Logging {\n"
        f"        Level = {_hcl_string(level)}\n"
        f'        Format = "{log_format}"\n'
        "        File {\n"
        f"            Directory = {_hcl_string(directory_posix)}\n"
        f"            Prefix = {_hcl_string(prefix)}\n"
        '            Rotation = "Never"\n'
        "        }\n"
        "    }\n"
    )
    return text[: open_index + 1] + block + text[open_index + 1 :]


def inject_listener_legacy_mode(text: str) -> str:
    """在 ``Listeners.Http`` 块开头插入 ``LegacyMode = true``，返回新文本。

    Demon 与 Archon 的 HTTP 信封头字段顺序不同：Demon 是
    ``size|magic|agent_id``，Archon 是 ``size|agent_id|magic``。Specter 走
    Demon 兼容回连路径，listener 必须显式打开 LegacyMode；否则 master 会按
    Archon 头解析，把 magic（0xDEADBEEF）当成 agent_id，解密后的 metadata
    对不上，checkin 被当成坏包并回 404。

    已经写了 LegacyMode 时原样返回：重复键会让 yaotl 解析失败，而本函数的
    语义是“确保打开”，不是“只能调用一次”。
    """
    listeners_body = _block_body(text, "Listeners")
    if listeners_body is None:
        raise ValueError("profile 缺少 Listeners 块，无法注入 LegacyMode")
    http_body = _block_body(listeners_body, "Http")
    if http_body is None:
        raise ValueError("profile 缺少 Listeners.Http 块，无法注入 LegacyMode")
    if re.search(
        r"(?<![A-Za-z0-9_])LegacyMode\s*=", _mask_comments_and_strings(http_body)
    ):
        return text

    masked = _mask_comments_and_strings(text)
    listeners_match = re.search(_BLOCK_HEADER_TEMPLATE.format(name="Listeners"), masked)
    if listeners_match is None:
        raise ValueError("profile 的 Listeners 块头无法定位")
    http_match = re.search(
        _BLOCK_HEADER_TEMPLATE.format(name="Http"), masked[listeners_match.start() :]
    )
    if http_match is None:
        raise ValueError("profile 的 Listeners.Http 块头无法定位")
    open_index = masked.find("{", listeners_match.start() + http_match.start())
    if open_index < 0:
        raise ValueError("profile 的 Listeners.Http 块头没有左花括号")
    # 缩进与 Http 块内其它字段保持一致，避免生成难以阅读的临时 profile。
    return text[: open_index + 1] + "\n        LegacyMode = true\n" + text[open_index + 1 :]


def port_in_use(port: int, host: str = "127.0.0.1") -> bool:
    """用 bind 探测端口是否已被占用。

    不加 SO_REUSEADDR：该选项允许绑定到仍处于 TIME_WAIT 的端口，会让“刚退出
    但还没释放”的进程被误判成已释放。bind 失败即视为占用。
    """
    probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        probe.bind((host, port))
    except OSError:
        return True
    else:
        return False
    finally:
        probe.close()


def wake_desktop() -> None:
    """向当前交互桌面注入一次无副作用的 Shift 按键，唤醒空闲/熄屏的 DWM。

    Windows 在长时间无输入后可能暂停输出 present（Desktop Duplication
    只返回 WAIT_TIMEOUT，GDI 截图却仍能看到窗口）；测试夹具在启动采集前
    注入一次按键可稳定避开这个环境假失败。非 Windows 平台为空操作。
    """
    if sys.platform != "win32":
        return
    try:
        import ctypes

        user32 = ctypes.windll.user32
        vk_shift = 0x10
        keyeventf_keyup = 0x0002
        user32.keybd_event(vk_shift, 0, 0, 0)
        user32.keybd_event(vk_shift, 0, keyeventf_keyup, 0)
    except (AttributeError, OSError):
        pass


def webview_debug_env(port: int = WEBVIEW_DEBUG_PORT) -> dict[str, str]:
    """返回开启 WebView2 调试端口所需的额外环境变量。

    release 构建默认不带调试入口；注入这个环境变量后，master 的
    ``webview2_extra_args()`` 会把它原样交给 wry。因此必须连带 wry 的默认
    参数一起给出，否则 WebView2 会恢复右键迷你菜单与 SmartScreen 弹窗。
    """
    return {
        ENV_WEBVIEW2_EXTRA_ARGS: (
            f"{WEBVIEW2_DEFAULT_ARGS} --remote-debugging-port={port}"
        )
    }


def extract_page_url(targets: object) -> str | None:
    """从 CDP ``/json`` 的目标数组里取第一个页面的 URL。

    只认 ``type == "page"``：WebView2 还会列出 worker / iframe 目标，取错
    类型会拿到空 URL 或插件页，导致后面的构建判别失效。
    """
    if not isinstance(targets, list):
        return None
    for target in targets:
        if not isinstance(target, dict):
            continue
        if target.get("type") != "page":
            continue
        url = target.get("url")
        if isinstance(url, str) and url:
            return url
    return None


def read_webview_url(
    port: int = WEBVIEW_DEBUG_PORT,
    *,
    timeout: float = _CDP_TIMEOUT_SECS,
    interval: float = _CDP_POLL_INTERVAL_SECS,
) -> str:
    """轮询 CDP，返回主页面最终加载的 URL。

    跳过 ``about:blank``：那是 WebView2 的初始占位页，此时导航还没发生。
    预算内拿不到非空页面地址时抛 ScenarioFailed —— 调用方据此决定是判失败
    还是按“无桌面会话”跳过，但绝不能当成通过。
    """
    deadline = time.monotonic() + timeout
    last_reason = "调试端口未响应"
    endpoint = f"http://127.0.0.1:{port}{_CDP_TARGETS_PATH}"
    while time.monotonic() < deadline:
        # 单次请求不能吃掉全部预算：半开连接会一直等到 socket 超时，
        # 取剩余预算与单次上限的较小值，才能保证整体按 timeout 收口。
        remaining = max(deadline - time.monotonic(), 0.0)
        request_timeout = min(_CDP_REQUEST_TIMEOUT_SECS, remaining)
        if request_timeout <= 0:
            break
        try:
            with _CDP_OPENER.open(endpoint, timeout=request_timeout) as response:
                payload = json.loads(response.read().decode("utf-8"))
        except (OSError, ValueError, http.client.HTTPException) as exc:
            # 连接被拒 / 响应不完整 / JSON 未写完都归到这里，下一轮重试。
            last_reason = f"{type(exc).__name__}: {exc}"
            time.sleep(interval)
            continue
        page_url = extract_page_url(payload)
        if page_url and page_url != _BLANK_PAGE_URL:
            return page_url
        last_reason = f"页面仍停在 {page_url or '空地址'}"
        time.sleep(interval)
    raise ScenarioFailed(
        f"{timeout:.1f}s 内没从 WebView2 调试端口 {port} 读到页面地址（{last_reason}）"
    )


def classify_webview_url(url: str) -> str:
    """把页面 URL 归类为 ``devurl`` / ``custom-protocol`` / ``unknown``。

    返回分类名而不是布尔值：失败文案才能区分“release 缺 feature”和“页面
    根本不是预期的那两种”，免得把环境问题误报成构建问题。
    """
    lowered = url.lower()
    if DEV_URL_HOST_MARKER in lowered:
        return "devurl"
    if CUSTOM_PROTOCOL_HOST_MARKER in lowered:
        return "custom-protocol"
    return "unknown"


def assert_custom_protocol_url(url: str) -> None:
    """断言页面由 custom-protocol 加载，而不是 tauri.conf.json 的 devUrl。

    release 构建缺少 ``custom-protocol`` feature 时照样能编译、进程也能起，
    只是窗口去连 ``http://localhost:1420``；本机没有 vite 时就是白屏。
    资源被压缩内嵌后静态字符串无法判别，只能靠运行期 URL 做这条断言。
    """
    kind = classify_webview_url(url)
    if kind == "devurl":
        raise ScenarioFailed(
            f"产物以 devUrl 加载页面（{url}）：release 构建缺少 custom-protocol "
            "feature。用 `cargo build --release -p master --features custom-protocol` 重建"
        )
    if kind == "unknown":
        raise ScenarioFailed(f"无法识别的 WebView2 页面地址（{url}）")


def is_release_build(exe_path) -> bool:
    """按 cargo 输出布局判断 exe 是不是 release 构建。

    测试只从 ``target/release`` 或 ``target/debug`` 取产物，用父目录名判别
    足够稳。dev 构建按设计加载 devUrl，不参与 custom-protocol 断言。
    """
    return Path(exe_path).parent.name.lower() == "release"


#: v2 单 exe 默认数据库落点（DEFAULT_DATA_DIR + DEFAULT_DATABASE_FILE），
#: 相对进程工作目录；场景一律把 cwd 设成 run_dir，所以就是 run_dir/data/smartlink.sqlite。
DATABASE_RELATIVE_PATH = Path("data") / "smartlink.sqlite"

#: schema 就绪探针：ts_listeners 由迁移建表，表在就说明可以 seed 了。
_LISTENER_TABLE_PROBE_SQL = (
    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='ts_listeners'"
)


def database_path_for(run_dir) -> Path:
    """run_dir 下 v2 单 exe 的默认数据库路径（DEFAULT_DATA_DIR + DEFAULT_DATABASE_FILE）。"""
    return Path(run_dir) / DATABASE_RELATIVE_PATH


def listener_table_ready(db_path) -> bool:
    """只读探一次 ts_listeners 是否存在。

    库正在被应用写时也能查（WAL 多读一写）；打不开或还没建表都返回 False，
    交给调用方继续轮询。用 mode=ro 打开，避免探针顺手建出空库或写脏数据。
    """
    path = Path(db_path)
    if not path.is_file():
        return False
    try:
        # Windows 上 sqlite 的 URI 用反斜杠不稳，统一成正斜杠形式（D:/a/b.sqlite）。
        uri_path = path.as_posix()
        with sqlite3.connect(f"file:{uri_path}?mode=ro", uri=True) as connection:
            row = connection.execute(_LISTENER_TABLE_PROBE_SQL).fetchone()
    except sqlite3.Error:
        return False
    return bool(row and row[0])


def wait_for_database(
    run_dir,
    *,
    timeout: float,
    interval: float = _PORT_POLL_INTERVAL_SECS,
) -> Path:
    """轮询默认数据库，直到文件存在且 ts_listeners 已建好，返回库路径。

    只等“文件存在”不够：sqlite 在迁移前就把文件落盘了，紧接着 seed 会撞
    “no such table”。这里额外做一次只读 schema 探针，迁移没跑完就继续等；
    超时抛 TimeoutError，并在消息里带上两个判定项，方便区分“库没建”和
    “迁移没跑完”。
    """
    db_path = database_path_for(run_dir)
    deadline = time.monotonic() + timeout
    while True:
        if listener_table_ready(db_path):
            return db_path
        if time.monotonic() >= deadline:
            raise TimeoutError(
                f"{timeout:.1f}s 内数据库未就绪: {db_path}"
                f"（文件存在={db_path.is_file()}，ts_listeners 可查={listener_table_ready(db_path)}）"
            )
        time.sleep(interval)


def seed_listener_row(
    db_path,
    *,
    name: str,
    bind_port: int,
    callback_host: str,
    legacy_mode: bool = True,
    suppress_opsec_warnings: bool = True,
    uris=(),
    headers=(),
    port_conn: int | None = None,
    host_bind: str = "0.0.0.0",
) -> None:
    """预写一条 status='created' 的 HTTP listener，供启动时自动拉起。

    config 列存的是整个 tagged enum（core/src/database/listeners.rs:82），
    必须写 {"protocol":"http","config":{...}}；只写内层字段会反序列化失败。
    空 uris = 全放行（edge/src/listeners/http/handler.rs:152），空 headers =
    不要求额外请求头。status 写 'created' 才会被 start_created_listeners 捡走。

    ``host_bind`` 默认 ``0.0.0.0`` 保持原有 IPv4 行为；纯 IPv6 场景可传
    ``"::"``（通配）或 ``"[::]"``（Rust 侧 ``format_host_port`` 同样接受），
    原样写进 config JSON。
    """
    inner = {
        "name": name,
        "hosts": [callback_host],
        "host_bind": host_bind,
        "host_rotation": "round-robin",
        "port_bind": int(bind_port),
        "port_conn": int(port_conn if port_conn is not None else bind_port),
        "uris": list(uris),
        "headers": list(headers),
        "secure": False,
        "behind_redirector": False,
        "legacy_mode": bool(legacy_mode),
        "suppress_opsec_warnings": bool(suppress_opsec_warnings),
    }
    config_json = json.dumps({"protocol": "http", "config": inner}, ensure_ascii=False)
    connection = sqlite3.connect(str(db_path))
    try:
        connection.execute(
            "INSERT OR REPLACE INTO ts_listeners (name, protocol, config, status, last_error) "
            "VALUES (?, 'http', ?, 'created', NULL)",
            (name, config_json),
        )
        connection.commit()
    finally:
        connection.close()


def start_app(
    exe_path,
    profile_path,
    *,
    cwd=None,
    stdout=None,
    extra_env: dict[str, str] | None = None,
) -> subprocess.Popen:
    """启动单 exe，返回 Popen。

    环境变量里必须删掉 RUST_LOG 与 SMARTLINK_PROFILE：前者会盖过 profile 的
    Logging.Level，后者会让 --profile 以外的路径生效，两者都会让“临时
    profile”的假设失效。SMARTLINK_LOG_DIR / SMARTLINK_LOG_PREFIX 同理：
    宿主机若设过，日志会写到场景找不到的地方，必须由 extra_env 显式指定。
    Windows 上追加 CREATE_NO_WINDOW，避免每次测试弹黑框。

    ``stdout`` 传文件对象时 stderr 一并重定向到同一个文件，方便失败时看崩溃
    输出；不传则两者都丢弃，避免管道写满把子进程卡死。
    """
    exe = Path(exe_path).resolve()
    profile = Path(profile_path).resolve()
    env = dict(os.environ)
    env.pop("RUST_LOG", None)
    env.pop("SMARTLINK_PROFILE", None)
    env.pop("SMARTLINK_LOG_DIR", None)
    env.pop("SMARTLINK_LOG_PREFIX", None)
    if extra_env:
        env.update({key: str(value) for key, value in extra_env.items()})

    creationflags = 0
    if sys.platform == "win32":
        # 隐藏控制台窗口；测试由 harness 后台拉起，不需要用户看见。
        creationflags = subprocess.CREATE_NO_WINDOW

    workdir = Path(cwd).resolve() if cwd is not None else exe.parent
    target_stdout = stdout if stdout is not None else subprocess.DEVNULL
    target_stderr = subprocess.STDOUT if stdout is not None else subprocess.DEVNULL
    return subprocess.Popen(
        [str(exe), "--profile", str(profile)],
        cwd=str(workdir),
        env=env,
        stdout=target_stdout,
        stderr=target_stderr,
        creationflags=creationflags,
    )

def find_new_log_files(directory, prefix: str, since: float) -> list[Path]:
    """列出本次运行之后产生的日志文件，按 mtime 升序。

    条件：文件名以 ``prefix`` 开头、mtime 不早于 ``since`` 减去 1 秒容差。
    容差用于抵消文件系统时间戳精度与“先建文件后写首行”的时序差。
    """
    base = Path(directory)
    if not base.is_dir():
        return []
    threshold = since - _MTIME_SLACK_SECS
    found: list[Path] = []
    for entry in base.glob(f"{prefix}*"):
        if not entry.is_file():
            continue
        try:
            mtime = entry.stat().st_mtime
        except OSError:
            # 文件刚被轮转删除，跳过即可，不影响其余候选。
            continue
        if mtime >= threshold:
            found.append(entry)
    found.sort(key=lambda path: path.stat().st_mtime)
    return found


def wait_for_log_line(
    directory,
    prefix: str,
    needle: str,
    *,
    since: float,
    timeout: float,
    interval: float = _PORT_POLL_INTERVAL_SECS,
) -> Path:
    """轮询本次运行的新日志，直到某行包含 ``needle``，返回命中的文件路径。

    只扫描 ``since`` 之后出现的文件，历史日志里的同名行不会被误认成这次启动。
    超时抛 TimeoutError，消息里列出扫过的文件名，方便判断是“没写日志”还是
    “日志写到了别处”。启动阶段的日志文件很小，每次整读的代价可以接受。
    """
    deadline = time.monotonic() + timeout
    last_candidates: list[Path] = []
    while True:
        last_candidates = find_new_log_files(directory, prefix, since)
        for path in last_candidates:
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                # 轮转或写入中的短暂不可读，下一轮再试。
                continue
            if needle in text:
                return path
        if time.monotonic() >= deadline:
            names = ", ".join(path.name for path in last_candidates) or "(无新日志)"
            raise TimeoutError(
                f"{timeout:.1f}s 内未在 {directory} 的日志里找到 {needle!r}；"
                f"已扫描: {names}"
            )
        time.sleep(interval)


def _tcp_probe_target(host: str, port: int) -> tuple[int, tuple]:
    """把主机字面量 / 主机名转成 socket 族与 connect 地址。

    IPv6 字面量含冒号（``::1`` 或带方括号的 ``[::1]``），按 RFC 3986 去方括号
    后走 ``AF_INET6``；IPv4 与主机名保持原样走 ``AF_INET``。
    """
    bare = host[1:-1] if host.startswith("[") and host.endswith("]") else host
    family = socket.AF_INET6 if ":" in bare else socket.AF_INET
    return family, (bare, port)


def wait_for_port_or_exit(
    proc: subprocess.Popen,
    host: str,
    port: int,
    *,
    timeout: float,
    interval: float = _PORT_POLL_INTERVAL_SECS,
) -> None:
    """进程存活期间轮询端口，直到可建立 TCP 连接。

    ``host`` 支持 IPv6 字面量（``::1`` / ``[::1]``），按地址自动选协议族。
    两个失败分支分别报清楚：进程提前退出（带退出码）说明启动即崩；端口在
    预算内没打开说明卡在配置或 listener 初始化。两者都抛 ScenarioFailed，
    避免场景把崩溃误当成单纯的超时。
    """
    family, address = _tcp_probe_target(host, port)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        returncode = proc.poll()
        if returncode is not None:
            raise ScenarioFailed(f"应用启动后提前退出，退出码 {returncode}")
        probe = socket.socket(family, socket.SOCK_STREAM)
        try:
            probe.settimeout(1.0)
            probe.connect(address)
            return
        except OSError:
            time.sleep(interval)
        finally:
            probe.close()
    raise ScenarioFailed(f"{timeout:.1f}s 内端口 {host}:{port} 未打开")


def count_established_from_netstat(output: str, port: int) -> int:
    """统计 ``netstat -ano`` 输出里连到指定本地端口的 ESTABLISHED 行数。

    只认 TCP 行：UDP 没有 ESTABLISHED 状态，混进来会虚高。本地地址字段形如
    ``127.0.0.1:19200``，用后缀匹配而不是按冒号切分，避免 IPv6 地址干扰。
    """
    total = 0
    suffix = f":{port}"
    for line in output.splitlines():
        fields = line.split()
        if len(fields) < 4:
            continue
        if fields[0].upper() != "TCP":
            continue
        if not fields[3].upper().startswith("ESTABLISHED"):
            continue
        if not fields[1].endswith(suffix):
            continue
        total += 1
    return total


def count_established_from_ss(output: str, port: int) -> int:
    """统计 ``ss -tan`` 输出里本地端口匹配的 ESTAB / ESTABLISHED 行数。"""
    total = 0
    suffix = f":{port}"
    for line in output.splitlines():
        fields = line.split()
        if len(fields) < 4:
            continue
        if fields[0].upper() not in ("ESTAB", "ESTABLISHED"):
            continue
        if not fields[3].endswith(suffix):
            continue
        total += 1
    return total


def count_established(port: int, *, timeout: float = 10.0) -> int:
    """跑一次系统命令统计到本地端口的已建立 TCP 连接数。

    Windows 用 ``netstat -ano``（不带 ``-p tcp``：该过滤只输出 IPv4，会漏掉
    ``tcpv6`` 连接，纯 IPv6 场景会误判成 0），解析时只认 TCP 行；其它平台用
    ``ss -tan``。命令失败或超时直接抛 ScenarioFailed —— 统计不准会让“回连成功”
    的断言变成假绿。
    """
    if sys.platform == "win32":
        command = ["netstat", "-ano"]
        parser = count_established_from_netstat
    else:
        command = ["ss", "-tan"]
        parser = count_established_from_ss
    try:
        completed = subprocess.run(
            command,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ScenarioFailed(f"执行 {' '.join(command)} 失败: {exc}") from exc
    # 显式按字节读取再解码：Windows 控制台代码页是 GBK 等本地编码，而
    # PYTHONUTF8=1 会让 text=True 强行按 UTF-8 解码 netstat 输出并崩溃。
    codec = "mbcs" if sys.platform == "win32" else "utf-8"
    stdout = completed.stdout.decode(codec, errors="replace")
    stderr = completed.stderr.decode(codec, errors="replace")
    if completed.returncode != 0:
        raise ScenarioFailed(
            f"{' '.join(command)} 退出码 {completed.returncode}: {stderr.strip()}"
        )
    return parser(stdout, port)


def stop_process(
    proc: subprocess.Popen,
    *,
    ports=(),
    timeout: float = _STOP_TIMEOUT_SECS,
) -> int | None:
    """先 terminate 再 kill，最后等端口释放；返回进程退出码。

    terminate 之后给足时间让 Tauri 壳自己收尾（注销托盘、关 listener），超时
    再 kill。端口释放单独等，因为 Windows 上进程对象先退出、socket 句柄后
    关闭，立刻探测会误报“仍被占用”。端口在本函数预算内没释放时抛
    TimeoutError，交给上层当失败处理。
    """
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=timeout)
    returncode = proc.poll()
    for port in ports:
        deadline = time.monotonic() + _PORT_RELEASE_TIMEOUT_SECS
        while port_in_use(port):
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    f"进程已退出但端口 {port} 在 "
                    f"{_PORT_RELEASE_TIMEOUT_SECS:.0f}s 内未释放"
                )
            time.sleep(_PORT_POLL_INTERVAL_SECS)
    return returncode


def bootstrap_database(
    exe_path,
    profile_path,
    run_dir,
    *,
    timeout: float,
    stdout=None,
    extra_env: dict[str, str] | None = None,
) -> Path:
    """确保 run_dir 的默认数据库已建表，返回库路径。

    v2 启动时只从数据库 ts_listeners 里捡 status='created' 的行
    （app/src/core/boot/listeners.rs start_created_listeners），完全不读 profile
    的 Listeners 段。新 run 目录第一次启动时表还不存在，直接 seed 会撞
    "no such table"，所以这里先起一轮只等迁移落库的 bootstrap，再由调用方
    seed 后正式启动。

    表已存在时直接返回，不再多起一轮进程。bootstrap 进程没有业务 listener
    可回收，只用单实例锁端口做释放探针。
    """
    db_path = database_path_for(run_dir)
    if listener_table_ready(db_path):
        return db_path

    proc = start_app(
        exe_path,
        profile_path,
        cwd=run_dir,
        stdout=stdout,
        extra_env=extra_env,
    )
    try:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            returncode = proc.poll()
            if returncode is not None:
                raise ScenarioFailed(
                    f"bootstrap 启动后提前退出，退出码 {returncode}"
                )
            if listener_table_ready(db_path):
                return db_path
            time.sleep(_PORT_POLL_INTERVAL_SECS)
        raise TimeoutError(
            f"{timeout:.1f}s 内数据库未就绪: {db_path}"
            f"（文件存在={db_path.is_file()}，"
            f"ts_listeners 可查={listener_table_ready(db_path)}）"
        )
    finally:
        stop_process(proc, ports=(SINGLE_INSTANCE_PORT,))
