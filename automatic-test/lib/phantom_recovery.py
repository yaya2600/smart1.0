"""lib/phantom_recovery.py — Phantom 会话恢复场景的共享夹具。

场景 34 需要「拉远端进程 → 数日志行 → 只读查 SQLite → 轮询等待」四类动作，
全部收在这里，场景文件只保留编排与断言。这样单个场景文件不会突破仓库
「单模块 ≤300 非空行」的上限，后续其它代理的恢复场景也能直接复用。
"""

from __future__ import annotations

import re
import socket
import sqlite3
import time
from datetime import datetime
from pathlib import Path

from .deploy import DeployError, run_remote
from .phantom_remote import (
    PHANTOM_BIN,
    PID_MARKER,
    REMOTE_CMD_TIMEOUT_SECS,
    REMOTE_DIR,
    REMOTE_LOG,
    remote_alive,
)
from .wait import ScenarioFailed

#: Phantom 判定会话失效时打印的日志片段（session_recovery.rs）。
RECOVERY_LINE = "session appears dead"
#: 注册成功时打印的日志片段（register_with_retry 的成功分支）。
REGISTRATION_DONE_LINE = "registration complete"
#: 主循环心跳失败时打印的日志片段（run_loop.rs 的 Err 分支）。
CHECKIN_FAILED_LINE = "checkin failed"

#: 拉起 Phantom 的睡眠参数：1 秒基础间隔、0 抖动，保证 3 次失败在数秒内累计。
SLEEP_DELAY_MS = 1000
SLEEP_JITTER = 0

#: 远端日志轮询间隔（秒）；每次轮询都是一次 SSH，不能太密。
REMOTE_POLL_INTERVAL_SECS = 2.0
#: 本机 SQLite 轮询间隔（秒）。
DB_POLL_INTERVAL_SECS = 0.5
#: 探测本机出口地址时 UDP connect 的等待上限（秒）。
LOCAL_IP_PROBE_TIMEOUT_SECS = 2.0


def detect_local_ip(remote_host: str) -> str | None:
    """探测面朝靶机的本机地址；UDP connect 只选源地址，不发包。"""
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
            probe.settimeout(LOCAL_IP_PROBE_TIMEOUT_SECS)
            probe.connect((remote_host, 22))
            return probe.getsockname()[0]
    except OSError:
        return None


def start_remote_phantom(target, callback_url: str) -> int:
    """在靶机后台拉起 Phantom，返回远端 PID。

    整组重定向 + setsid：后台进程不能持有 SSH 通道的标准输出，否则 sshd
    要等 Phantom 退出才关闭信道，run_remote 会误报超时。
    """
    start_command = (
        f"( mkdir -p {REMOTE_DIR} && cd {REMOTE_DIR} && "
        f"exec setsid env RUST_LOG=info nohup {PHANTOM_BIN} --callback-url {callback_url} "
        f"--sleep-delay-ms {SLEEP_DELAY_MS} --sleep-jitter {SLEEP_JITTER} ) "
        f">{REMOTE_LOG} 2>&1 </dev/null & echo {PID_MARKER}$!"
    )
    output = run_remote(target, start_command, timeout=REMOTE_CMD_TIMEOUT_SECS)
    match = re.search(rf"{re.escape(PID_MARKER)}(\d+)", output)
    if match is None:
        raise ScenarioFailed(f"无法从远端启动回显里取出 PID: {output!r}")
    return int(match.group(1))


def remote_line_count(target, needle: str) -> int:
    """统计靶机 Phantom 日志里包含 needle 的行数；读不到返回 -1。"""
    # grep -c 在 0 命中时返回 1，用 || true 让整条命令保持成功。
    command = f"grep -c -- {needle!r} {REMOTE_LOG} 2>/dev/null || true"
    try:
        output = run_remote(target, command, timeout=REMOTE_CMD_TIMEOUT_SECS)
    except DeployError:
        return -1
    try:
        return int(output.strip() or "0")
    except ValueError:
        return -1


def parse_timestamp(value: str) -> datetime | None:
    """把 master 写的 ISO 时间（带 Z）解析成带时区 datetime。"""
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None


def _read_rows(db_path: Path, sql: str) -> list[tuple] | None:
    """只读打开数据库执行查询；库被迁移或独占锁住时返回 None。"""
    if not db_path.is_file():
        return None
    try:
        uri = f"{db_path.resolve().as_uri()}?mode=ro"
        connection = sqlite3.connect(uri, uri=True, timeout=1.0)
    except (OSError, sqlite3.Error):
        return None
    try:
        return connection.execute(sql).fetchall()
    except sqlite3.Error:
        return None
    finally:
        connection.close()


def active_row_since(db_path: Path, since: datetime) -> tuple[int, str] | None:
    """找一条 active=1 且 last_call_in 不早于 since 的 agent 记录。

    只读打开；库正在迁移或被新进程独占用时返回 None，交给轮询重试。
    """
    rows = _read_rows(db_path, "SELECT agent_id, active, last_call_in FROM ts_agents")
    if rows is None:
        return None
    for agent_id, active, last_call_in in rows:
        if not active:
            continue
        parsed = parse_timestamp(str(last_call_in))
        if parsed is not None and parsed >= since:
            return int(agent_id), str(last_call_in)
    return None


def latest_row_identity(db_path: Path) -> tuple[int, str] | None:
    """取当前 last_call_in 最新的一条记录，作为重启前的对照。"""
    rows = _read_rows(
        db_path,
        "SELECT agent_id, last_call_in FROM ts_agents ORDER BY last_call_in DESC LIMIT 1",
    )
    if not rows:
        return None
    return int(rows[0][0]), str(rows[0][1])


def wait_session_dead(target, remote_pid: int, timeout: float) -> int:
    """等 Phantom 自己判定会话失效（连续失败已达阈值）。

    返回命中的 `session appears dead` 行数。这个等待同时承担「让 master
    保持停机足够久」的职责：少于 3 个心跳周期的停机不会触发任何失败，
    恢复链路也就不会被验证到。
    """
    deadline = time.monotonic() + timeout
    seen = 0
    while time.monotonic() < deadline:
        if not remote_alive(target, remote_pid):
            raise ScenarioFailed(f"靶机 Phantom（PID {remote_pid}）在判定会话失效前退出")
        seen = remote_line_count(target, RECOVERY_LINE)
        if seen >= 1:
            return seen
        time.sleep(REMOTE_POLL_INTERVAL_SECS)
    failed = remote_line_count(target, CHECKIN_FAILED_LINE)
    raise ScenarioFailed(
        f"{timeout:.0f}s 内 Phantom 未判定会话失效："
        f"{RECOVERY_LINE!r}={seen} 行、{CHECKIN_FAILED_LINE!r}={failed} 行；"
        "master 停机时间可能短于心跳失败阈值"
    )


def wait_recovery_logs(
    target,
    remote_pid: int,
    *,
    dead_baseline: int,
    done_baseline: int,
    timeout: float,
) -> tuple[int, int]:
    """等重注册完成；返回 (失效行数, 注册完成行数)。

    以重启前的基线为参照，避免把重启前的日志算进本轮验收。
    """
    deadline = time.monotonic() + timeout
    seen_dead = dead_baseline
    seen_done = done_baseline
    while time.monotonic() < deadline:
        if not remote_alive(target, remote_pid):
            raise ScenarioFailed(f"靶机 Phantom（PID {remote_pid}）在恢复前退出")
        seen_dead = remote_line_count(target, RECOVERY_LINE)
        seen_done = remote_line_count(target, REGISTRATION_DONE_LINE)
        if seen_dead >= dead_baseline and seen_done > done_baseline:
            return seen_dead, seen_done
        time.sleep(REMOTE_POLL_INTERVAL_SECS)
    raise ScenarioFailed(
        f"{timeout:.0f}s 内未观察到重注册完成："
        f"{RECOVERY_LINE!r}={seen_dead} 行（基线 {dead_baseline}）、"
        f"{REGISTRATION_DONE_LINE!r}={seen_done} 行（基线 {done_baseline}）"
    )


def wait_active_row_since(
    db_path: Path, since: datetime, timeout: float
) -> tuple[int, str]:
    """等一条重启后仍在线的 agent 记录。"""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        row = active_row_since(db_path, since)
        if row is not None:
            return row
        time.sleep(DB_POLL_INTERVAL_SECS)
    raise ScenarioFailed(f"{timeout:.0f}s 内数据库没有出现重启后的活跃 agent 记录")