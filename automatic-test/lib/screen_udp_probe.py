"""屏幕流 2601 测试辅助：2590 载荷、UDP 中继、帧汇统计采样。

场景 37 需要在不改内核参数的前提下模拟一条 10 秒断链：在 Specter 与
SmartLink 的 2601 之间插一个本机 UDP 中继，暂停时双向丢包但继续收包，
避免系统缓冲区积压造成恢复后一次涌入旧帧。

本模块只用标准库，方便在最小测试机上跑。
"""

from __future__ import annotations

import base64
import heapq
import json
import random
import select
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

#: 中继线程的 select 轮询上限，单位秒；决定延迟包出队与 close() 的响应速度。
_RELAY_POLL_SECS = 0.02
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


def _validate_impairment(delay_ms: float, jitter_ms: float, loss_rate: float) -> None:
    """校验链路损伤参数；构造与动态更新共用同一套边界。"""
    if delay_ms < 0 or jitter_ms < 0:
        raise ValueError("延迟与抖动不能为负")
    if not 0.0 <= loss_rate <= 1.0:
        raise ValueError(f"丢包率必须在 [0, 1] 内: {loss_rate}")


class UdpRelay:
    """单个 UDP socket 的双向中继，可暂停，可注入延迟/抖动/丢包。

    拓扑：agent -> 127.0.0.1:2607（本中继）-> 127.0.0.1:2601（应用）；
    应用回包从 2601 发到中继的 2607，再转回最近一次发来数据的 agent 地址。
    暂停时仍然收包，只是不转发，防止内核接收缓冲堆满后恢复瞬移。

    损伤参数在构造时或 ``set_impairment`` 中设置：``delay_ms`` 是单方向
    基础延迟，``jitter_ms`` 在 ``±jitter_ms`` 内均匀抖动，``loss_rate`` 是
    单方向随机丢包比例，``seed`` 固定随机序列便于复现。双向各 100ms 延迟
    叠加约 200ms RTT；延迟包用最小堆按到期时间出队，不阻塞收包线程。
    """

    def __init__(
        self,
        listen_port: int = RELAY_PORT,
        target_port: int = SCREEN_UDP_PORT,
        *,
        delay_ms: float = 0.0,
        jitter_ms: float = 0.0,
        loss_rate: float = 0.0,
        seed: int | None = None,
        host: str = "127.0.0.1",
    ):
        # 先校验参数再建 socket，非法构造不能泄漏已绑定的端口。
        _validate_impairment(delay_ms, jitter_ms, loss_rate)
        # 去掉调用方可能带的方括号：[::1] 与 ::1 都按裸地址交给 socket。
        bare_host = host[1:-1] if host.startswith("[") and host.endswith("]") else host
        # 含冒号即 IPv6 字面量；IPv4 与主机名继续走 AF_INET，默认行为不变。
        family = socket.AF_INET6 if ":" in bare_host else socket.AF_INET
        self._target = (bare_host, target_port)
        self._sock = socket.socket(family, socket.SOCK_DGRAM)
        self._sock.bind((bare_host, listen_port))
        self._sock.setblocking(False)
        self._paused = threading.Event()
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._agent_addr: tuple[str, int] | None = None
        self._thread: threading.Thread | None = None
        # 延迟出队队列：(到期 monotonic 秒, 递增序号, 数据, 目标地址, 是否 agent 发来)。
        self._pending: list[tuple[float, int, bytes, tuple[str, int], bool]] = []
        self._pending_seq = 0
        self._rng = random.Random()
        self._delay_s = 0.0
        self._jitter_s = 0.0
        self._loss_rate = 0.0
        self.set_impairment(
            delay_ms=delay_ms, jitter_ms=jitter_ms, loss_rate=loss_rate, seed=seed
        )
        #: 累计转发计数，供断言证明暂停期间确实没有转发，或损伤阶段确有流量。
        self.forwarded_from_agent = 0
        self.forwarded_to_agent = 0
        #: 因注入丢包而丢弃的计数；暂停造成的丢弃不计入这里。
        self.dropped_from_agent = 0
        self.dropped_to_agent = 0

    @property
    def agent_addr(self) -> tuple[str, int] | None:
        """最近一次发来数据的 agent 地址；暂停时保留，恢复后继续用。"""
        with self._lock:
            return self._agent_addr

    @property
    def local_port(self) -> int:
        """实际绑定的监听端口；传 0 时由系统分配，供单测取回。"""
        return int(self._sock.getsockname()[1])

    def set_impairment(
        self,
        *,
        delay_ms: float = 0.0,
        jitter_ms: float = 0.0,
        loss_rate: float = 0.0,
        seed: int | None = None,
    ) -> None:
        """更新链路损伤参数；传默认值即恢复为无损伤直通。"""
        _validate_impairment(delay_ms, jitter_ms, loss_rate)
        with self._lock:
            self._delay_s = delay_ms / 1000.0
            self._jitter_s = jitter_ms / 1000.0
            self._loss_rate = loss_rate
            if seed is not None:
                self._rng = random.Random(seed)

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
            self._flush_due()
            timeout = self._next_wait()
            try:
                readable, _, _ = select.select([self._sock], [], [], timeout)
            except (OSError, ValueError):
                # close() 关掉 socket 后 select 会抛错，正常退出。
                return
            if not readable:
                continue
            try:
                data, addr = self._sock.recvfrom(65535)
            except BlockingIOError:
                continue
            except OSError:
                if self._stop.is_set():
                    return
                # Windows 上对端端口关闭时 recvfrom 可能返回 WSAECONNRESET；
                # 与普通丢包一样忽略，继续下一轮。
                continue
            self._handle_datagram(data, addr)

    def _next_wait(self) -> float:
        """下一次 select 的超时：不超过轮询上限，并赶在最早延迟包到期前醒来。"""
        with self._lock:
            wait = _RELAY_POLL_SECS
            if self._pending:
                due = self._pending[0][0] - time.monotonic()
                wait = min(wait, max(0.0, due))
            return wait

    def _handle_datagram(self, data: bytes, addr: tuple[str, int]) -> None:
        # IPv6 的 recvfrom 返回 4 元组 (host, port, flowinfo, scopeid)；
        # 统一裁成 (host, port)，才能与 2 元组目标地址比较并原样发回。
        addr = (addr[0], addr[1])
        with self._lock:
            if addr == self._target:
                dest = self._agent_addr
                if dest is None:
                    return
                from_agent = False
            else:
                self._agent_addr = addr
                dest = self._target
                from_agent = True

            if self._paused.is_set():
                return
            if self._loss_rate > 0.0 and self._rng.random() < self._loss_rate:
                if from_agent:
                    self.dropped_from_agent += 1
                else:
                    self.dropped_to_agent += 1
                return

            delay = self._delay_s
            if self._jitter_s > 0.0:
                delay += self._rng.uniform(-self._jitter_s, self._jitter_s)
            if delay > 0.0:
                self._pending_seq += 1
                due = time.monotonic() + delay
                heapq.heappush(self._pending, (due, self._pending_seq, data, dest, from_agent))
                return
            self._send(data, dest, from_agent)

    def _flush_due(self) -> None:
        """把已到期的延迟包按入队顺序发出去；暂停期间到期的包直接丢弃。"""
        now = time.monotonic()
        with self._lock:
            while self._pending and self._pending[0][0] <= now:
                _, _, data, dest, from_agent = heapq.heappop(self._pending)
                if self._paused.is_set():
                    continue
                self._send(data, dest, from_agent)

    def _send(self, data: bytes, dest: tuple[str, int], from_agent: bool) -> None:
        """发送一个包并累加对应方向的转发计数；调用方需持有 ``_lock``。"""
        try:
            self._sock.sendto(data, dest)
        except OSError:
            return
        if from_agent:
            self.forwarded_from_agent += 1
        else:
            self.forwarded_to_agent += 1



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