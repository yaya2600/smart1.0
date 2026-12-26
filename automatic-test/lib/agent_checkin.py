"""
lib/agent_checkin.py — Specter 回连黑盒夹具。

场景 31 要验证的不是“能否构建载荷”，而是“单 exe 起来之后，一个真实的
Specter 进程能不能连上 listener 并完成 checkin”。本模块只放可单测的纯逻辑：
挑可执行文件、拼命令行、统计 SQLite 里的 agent 行、轮询 ESTABLISHED 连接、
读失败日志尾部。真正的进程拉起与回收留在场景里，便于按运行上下文跳过。

依赖只有标准库，不导入 test.py，避免单测反向拖入整个 harness。
"""

from __future__ import annotations

import sqlite3
import time
from pathlib import Path

from .app_boot import count_established
from .wait import ScenarioFailed

# Specter 可执行文件候选，按固定优先级从前往后取第一个存在的文件。
# 顺序是刻意的：msvc-release 是静态 CRT 的生产形态，体积最小、依赖最少；
# 其次是一般 release；debug 只在本机调试时兜底。这里不按 mtime 选，
# 因为黑盒验证要的是“可用的生产形态”，不是“最近一次编译的产物”。
SPECTER_EXE_CANDIDATES: tuple[tuple[str, ...], ...] = (
    ("target", "x86_64-pc-windows-msvc", "release", "specter.exe"),
    ("target", "release", "specter.exe"),
    ("target", "debug", "specter.exe"),
)

# listener 与 agent 都走本机回环，不依赖外部网络。
DEFAULT_CALLBACK_HOST = "127.0.0.1"

# 场景用的短睡眠：默认 5000 ms 会让首个 checkin 等太久，1 秒足够拉开一轮。
DEFAULT_SLEEP_DELAY_MS = 1000

# 抖动设 0，保证等待窗口可预测；抖动只影响真实部署，不影响黑盒判据。
DEFAULT_SLEEP_JITTER = 0

# 轮询 ESTABLISHED 的间隔（秒）。0.4 秒在 90 秒预算内约 225 次采样，
# 既能快速收敛，也不会让 netstat 调用本身成为瓶颈。
_ESTABLISHED_POLL_INTERVAL_SECS = 0.4

# 轮询 ts_agents 行数的间隔（秒）。checkin 落库走 DeferredWrite 队列，
# TCP 连上之后还要再等一小会儿，0.2 秒足够快且不会把 SQLite 打开关闭打满。
_AGENT_ROW_POLL_INTERVAL_SECS = 0.2

# 失败时打印的日志尾部行数。够看到 checkin / 报错，又不会把整个日志刷屏。
_TAIL_MAX_LINES = 40

# 只读查询：ts_agents 每完成一次 checkin 就会新增一行。
_AGENT_COUNT_SQL = "SELECT COUNT(*) FROM ts_agents"


def resolve_specter_exe(repo_root) -> Path | None:
    """按固定优先级找 Specter 可执行文件；都不存在时返回 None。

    返回值只表示“文件存在”，不保证能运行；能否运行由场景里的实际启动验证。
    """
    root = Path(repo_root)
    for parts in SPECTER_EXE_CANDIDATES:
        candidate = root.joinpath(*parts)
        if candidate.is_file():
            return candidate
    return None


def build_callback_url(host: str, port: int) -> str:
    """拼 Specter 的 ``--callback-url``：HTTP + 主机 + 端口，不带路径。

    IPv6 字面量按 RFC 3986 必须带方括号（如 ``http://[::1]:19200``）；
    调用方传裸 ``::1`` 时自动补，已带方括号则不重复包。IPv4 与主机名
    不含冒号，原样输出。
    """
    if ":" in host and not (host.startswith("[") and host.endswith("]")):
        host = f"[{host}]"
    return f"http://{host}:{port}"


def build_specter_command(
    exe,
    callback_url: str,
    *,
    listener_pub_key: str | None = None,
    sleep_delay_ms: int = DEFAULT_SLEEP_DELAY_MS,
    sleep_jitter: int = DEFAULT_SLEEP_JITTER,
) -> list[str]:
    """拼 Specter 启动参数。

    默认只放回连必需的四个开关：回调地址与睡眠参数。其余（init secret、
    DoH 等）走默认值，保证调用方拿到的是最小回连路径。

    传 ``listener_pub_key`` 时在回调地址之后插入 ECDH 公钥开关：非 legacy
    listener 会在注册阶段下发自己的公钥，agent 必须带同一把公钥才能建立
    ECDH 会话；没有会话就不会打开 UDP 屏幕通道。公钥放在睡眠参数之前，
    保证“连接目标在前、调优参数在后”的阅读顺序。
    """
    command = [
        str(exe),
        "--callback-url",
        callback_url,
    ]
    if listener_pub_key is not None:
        command.extend(["--listener-pub-key", listener_pub_key])
    command.extend(
        [
            "--sleep-delay-ms",
            str(int(sleep_delay_ms)),
            "--sleep-jitter",
            str(int(sleep_jitter)),
        ]
    )
    return command


def count_agents_in_sqlite(db_path) -> int | None:
    """只读统计 ``ts_agents`` 行数；无法读取时返回 None。

    为什么吞异常：WAL 尚未 checkpoint、库文件正在创建、schema 还没迁移完，
    都会让查询短暂失败。调用方（``wait_for_agent_row``）把 None 当成“还没
    到时候”，继续轮询，而不是把它当成 checkin 失败。
    """
    path = Path(db_path)
    if not path.is_file():
        return None
    try:
        # as_uri 会做百分号编码，路径里的空格和中文不会破坏 URI。
        uri = f"{path.resolve().as_uri()}?mode=ro"
        connection = sqlite3.connect(uri, uri=True)
    except (OSError, sqlite3.Error):
        return None
    try:
        row = connection.execute(_AGENT_COUNT_SQL).fetchone()
    except sqlite3.Error:
        return None
    finally:
        # 连接上下文管理器只提交事务、不关连接；Windows 上不显式关闭会锁住文件。
        connection.close()
    if not row:
        return None
    return int(row[0])


def wait_for_agent_row(
    db_path,
    *,
    timeout: float,
    interval: float = _AGENT_ROW_POLL_INTERVAL_SECS,
    counter=count_agents_in_sqlite,
) -> int:
    """轮询 ``ts_agents`` 行数，出现第一条 agent 记录即返回行数。

    为什么这是主判据：ESTABLISHED 只证明 TCP 三握完成，DEMON_INIT 仍可能
    因为头布局、密钥或 metadata 解析失败而被 listener 回 404；只有落库成功
    才说明整条 checkin 链路（传输 → 解析 → 建档 → 入库）真的跑通了。

    ``counter`` 可注入：单测用假函数覆盖“先 None 后命中”和“一直为空”两条
    路径，不需要真实 master 或 SQLite 文件。
    """
    deadline = time.monotonic() + timeout
    last_count: int | None = None
    while True:
        last_count = counter(db_path)
        if last_count is not None and last_count >= 1:
            return last_count
        if time.monotonic() >= deadline:
            shown = "不可读" if last_count is None else str(last_count)
            raise ScenarioFailed(
                f"{timeout:.1f}s 内 ts_agents 没有新增行（最后一次计数 {shown}）"
            )
        time.sleep(interval)


def wait_for_established(
    port: int,
    *,
    timeout: float,
    interval: float = _ESTABLISHED_POLL_INTERVAL_SECS,
    counter=count_established,
) -> int:
    """轮询本地端口的 ESTABLISHED 连接数，达到 1 条即返回。

    ``counter`` 可注入，单测用假函数即可覆盖“立即命中”和“超时”两条路径，
    不必真的建立 TCP 连接。计数函数自身抛出的 ScenarioFailed 原样上抛。
    """
    deadline = time.monotonic() + timeout
    last_count = 0
    while True:
        last_count = counter(port)
        if last_count >= 1:
            return last_count
        if time.monotonic() >= deadline:
            raise ScenarioFailed(
                f"{timeout:.1f}s 内端口 {port} 没有 ESTABLISHED 连接"
                f"（最后一次计数 {last_count}）"
            )
        time.sleep(interval)


def tail_text(path, max_lines: int = _TAIL_MAX_LINES) -> str:
    """读文本文件末尾若干行；文件不可读时返回空串。

    用于失败诊断：Specter 的 stdout 与 master 日志都可能正在写入，只读不加
    锁，读不到就当作没有，不让诊断本身再抛错。
    """
    try:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""
    lines = text.splitlines()
    if len(lines) <= max_lines:
        return "\n".join(lines)
    return "\n".join(lines[-max_lines:])