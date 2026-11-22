"""屏幕流 2601 测试辅助：2590 载荷、UDP 中继、帧汇统计采样。

场景 37 需要在不改内核参数的前提下模拟一条 10 秒断链：在 Specter 与
SmartLink 的 2601 之间插一个本机 UDP 中继，暂停时双向丢包但继续收包，
避免系统缓冲区积压造成恢复后一次涌入旧帧。

本模块只用标准库，方便在最小测试机上跑。
"""

from __future__ import annotations

import base64
import json
import socket
import threading
import time
from pathlib import Path

#: 2590 载荷动作码：1 = 启动屏幕流（见 agent/specter/src/agent/screen_udp.rs）。
SCREEN_ACTION_START = 1
#: 中继监听口与 SmartLink 屏幕 UDP 默认口（core/src/screen_udp.rs:46）。
RELAY_PORT = 2607
SCREEN_UDP_PORT = 2601
#: core/src/frame_sink.rs:88 的统计日志消息，5 秒一条。
STATS_MESSAGE = "screen frame sink stats"

#: 中继线程的收包轮询粒度，单位秒；决定 close() 的响应速度。
_RELAY_POLL_SECS = 0.2
#: 统计采样的轮询间隔，单位秒；日志每 5 秒一条，0.5 秒足够及时。
_STATS_POLL_SECS = 0.5
#: 日志文件 mtime 容差，单位秒；抵消文件系统时间戳精度。
_MTIME_SLACK_SECS = 1.0


def screen_payload(host: str, port: int = RELAY_PORT) -> str:
    """拼 2590 载荷：action + 大端端口 + host 长度 + UTF-8 host。"""
    raw = host.encode("utf-8")
    if len(raw) > 255:
        raise ValueError(f"host 过长，无法放进 1 字节长度字段: {host!r}")
    body = bytes([SCREEN_ACTION_START, (port >> 8) & 0xFF, port & 0xFF, len(raw)])
    return base64.b64encode(body + raw).decode("ascii")


class UdpRelay:
    """单个 UDP socket 的双向中继，可暂停。

    拓扑：agent -> 127.0.0.1:2607（本中继）-> 127.0.0.1:2601（应用）；
    应用回包从 2601 发到中继的 2607，再转回最近一次发来数据的 agent 地址。
    暂停时仍然 recvfrom，只是不 sendto，防止内核接收缓冲堆满后恢复瞬移。
    """

    def __init__(self, listen_port: int = RELAY_PORT, target_port: int = SCREEN_UDP_PORT):
        self._target = ("127.0.0.1", target_port)
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self._sock.bind(("127.0.0.1", listen_port))
        self._sock.settimeout(_RELAY_POLL_SECS)
        self._paused = threading.Event()
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._agent_addr: tuple[str, int] | None = None
        self._thread: threading.Thread | None = None
        #: 累计转发计数，供断言证明暂停期间确实没有转发。
        self.forwarded_from_agent = 0
        self.forwarded_to_agent = 0

    @property
    def agent_addr(self) -> tuple[str, int] | None:
        """最近一次发来数据的 agent 地址；暂停时保留，恢复后继续用。"""
        with self._lock:
            return self._agent_addr

    def start(self) -> None:
        """起后台转发线程；重复调用无副作用。"""
        if self._thread is not None:
            return
        self._thread = threading.Thread(target=self._run, name="screen-udp-relay", daemon=True)
        self._thread.start()

    def pause(self) -> None:
        """暂停双向转发，但保持收包。"""
        self._paused.set()

    def resume(self) -> None:
        """恢复双向转发。"""
        self._paused.clear()

    def close(self) -> None:
        """停线程并关 socket；可重复调用。"""
        self._stop.set()
        thread = self._thread
        if thread is not None:
            thread.join(timeout=2.0)
            self._thread = None
        try:
            self._sock.close()
        except OSError:
            pass

    def _run(self) -> None:
        while not self._stop.is_set():
            try:
                data, addr = self._sock.recvfrom(65535)
            except socket.timeout:
                continue
            except OSError:
                # close() 关掉 socket 后 recvfrom 会抛错，正常退出。
                return
            paused = self._paused.is_set()
            if addr == self._target:
                with self._lock:
                    agent = self._agent_addr
                if paused or agent is None:
                    continue
                try:
                    self._sock.sendto(data, agent)
                    self.forwarded_to_agent += 1
                except OSError:
                    continue
            else:
                with self._lock:
                    self._agent_addr = addr
                if paused:
                    continue
                try:
                    self._sock.sendto(data, self._target)
                    self.forwarded_from_agent += 1
                except OSError:
                    continue


class StatsProbe:
    """从 JSON 应用日志里增量读取指定 agent 的帧汇统计。

    只认 ``fields.message == "screen frame sink stats"`` 且
    ``fields.agent_id`` 精确等于目标十进制字符串的行（core/src/frame_sink.rs:88）。
    """

    def __init__(self, directory, prefix: str, agent_id: int):
        self._dir = Path(directory)
        self._prefix = prefix
        self._agent = str(agent_id)
        self._seen: set[tuple[str, int]] = set()

    def _scan(self) -> list[dict]:
        """扫描日志里尚未消费的统计行，按出现顺序返回。"""
        rows: list[dict] = []
        for path in self._log_files():
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            for line in text.splitlines():
                if STATS_MESSAGE not in line:
                    continue
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    # 轮转或写入中的半行，下一轮再读。
                    continue
                fields = record.get("fields") or {}
                if fields.get("message") != STATS_MESSAGE:
                    continue
                if str(fields.get("agent_id")) != self._agent:
                    continue
                key = (str(record.get("timestamp", "")), int(fields.get("stored", -1)))
                if key in self._seen:
                    continue
                self._seen.add(key)
                rows.append(
                    {
                        "timestamp": key[0],
                        "received": int(fields.get("received", 0)),
                        "stored": key[1],
                        "malformed": int(fields.get("malformed", 0)),
                        "fps": float(fields.get("fps", 0.0)),
                    }
                )
        return rows

    def _log_files(self) -> list[Path]:
        """按 mtime 升序列出本轮前缀日志；轮转文件一并纳入。"""
        files = [p for p in self._dir.glob(f"{self._prefix}*") if p.is_file()]
        files.sort(key=lambda p: p.stat().st_mtime)
        return files

    def wait_first(self, timeout: float) -> dict:
        """等第一条统计行；超时抛 TimeoutError。"""
        deadline = time.monotonic() + timeout
        while True:
            rows = self._scan()
            if rows:
                return rows[0]
            if time.monotonic() >= deadline:
                raise TimeoutError(f"{timeout:.1f}s 内没有出现 {STATS_MESSAGE}")
            time.sleep(_STATS_POLL_SECS)

    def sample(self, duration: float) -> list[dict]:
        """持续采样 ``duration`` 秒，返回这期间新出现的统计行。"""
        rows: list[dict] = []
        deadline = time.monotonic() + duration
        while time.monotonic() < deadline:
            rows.extend(self._scan())
            time.sleep(_STATS_POLL_SECS)
        rows.extend(self._scan())
        return rows

    def drain(self) -> list[dict]:
        """丢弃并返回当前已写入但尚未消费的统计行。"""
        return self._scan()