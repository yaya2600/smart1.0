"""UdpRelay 延迟/抖动/丢包注入回归测试。

用本机回环 UDP 伪终端代替 Specter 与 SmartLink：一个 socket 当发送端，
一个当应用收端，验证中继按配置推迟、丢弃或直通数据报，且计数口径一致。
"""

from __future__ import annotations

import socket
import sys
import time
import unittest
from pathlib import Path

_PKG_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_PKG_ROOT))

from lib.screen_udp_probe import UdpRelay  # noqa: E402


def _udp_socket(timeout: float = 1.0) -> socket.socket:
    """建一个绑定回环随机口的 IPv4 UDP socket。"""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))
    sock.settimeout(timeout)
    return sock


def _wait_counter(relay: UdpRelay, attr: str, expected: int, timeout: float = 0.5) -> int:
    """收端可能先于中继线程累加计数拿到包，给计数一个很短的收敛窗口。"""
    deadline = time.monotonic() + timeout
    value = getattr(relay, attr)
    while value < expected and time.monotonic() < deadline:
        time.sleep(0.005)
        value = getattr(relay, attr)
    return value


class TestUdpRelayImpairment(unittest.TestCase):
    def setUp(self) -> None:
        self.sink = _udp_socket()
        self.agent = _udp_socket()
        self.relay: UdpRelay | None = None

    def tearDown(self) -> None:
        if self.relay is not None:
            self.relay.close()
        self.sink.close()
        self.agent.close()

    def _start_relay(self, **kwargs) -> UdpRelay:
        relay = UdpRelay(
            listen_port=0, target_port=int(self.sink.getsockname()[1]), **kwargs
        )
        relay.start()
        self.relay = relay
        return relay

    def test_delay_defers_both_directions(self) -> None:
        relay = self._start_relay(delay_ms=80.0)
        relay_addr = ("127.0.0.1", relay.local_port)

        started = time.monotonic()
        self.agent.sendto(b"ping", relay_addr)
        data, _ = self.sink.recvfrom(4096)
        elapsed = time.monotonic() - started
        self.assertEqual(data, b"ping")
        self.assertGreaterEqual(elapsed, 0.06, "单向延迟未生效")
        self.assertLess(elapsed, 0.8, "延迟过大，疑似队列卡住")

        # 应用回包从 sink 端口发回中继监听口，中继按最近 agent 地址转回。
        self.sink.sendto(b"pong", relay_addr)
        reply, _ = self.agent.recvfrom(4096)
        self.assertEqual(reply, b"pong")
        self.assertEqual(_wait_counter(relay, "forwarded_from_agent", 1), 1)
        self.assertEqual(_wait_counter(relay, "forwarded_to_agent", 1), 1)

    def test_loss_rate_one_drops_then_recovers_when_cleared(self) -> None:
        relay = self._start_relay(loss_rate=1.0, seed=7)
        relay_addr = ("127.0.0.1", relay.local_port)

        self.agent.sendto(b"lost", relay_addr)
        self.sink.settimeout(0.3)
        with self.assertRaises(socket.timeout):
            self.sink.recvfrom(4096)
        self.assertEqual(relay.dropped_from_agent, 1)
        self.assertEqual(relay.forwarded_from_agent, 0)

        # 清除损伤后同一中继恢复直通，仍用之前记下的 agent 地址。
        relay.set_impairment()
        self.sink.settimeout(1.0)
        self.agent.sendto(b"pass", relay_addr)
        data, _ = self.sink.recvfrom(4096)
        self.assertEqual(data, b"pass")
        self.assertEqual(_wait_counter(relay, "dropped_from_agent", 1), 1)
        self.assertEqual(_wait_counter(relay, "forwarded_from_agent", 1), 1)

    def test_invalid_impairment_values_are_rejected(self) -> None:
        with self.assertRaises(ValueError):
            UdpRelay(delay_ms=-1.0)
        with self.assertRaises(ValueError):
            UdpRelay(loss_rate=1.5)


def _ipv6_loopback_available() -> bool:
    """探测本机 ::1 是否可绑定；系统禁用 IPv6 时返回 False。"""
    try:
        probe = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    except OSError:
        return False
    try:
        probe.bind(("::1", 0))
    except OSError:
        return False
    finally:
        probe.close()
    return True


def _ipv6_udp_socket(timeout: float = 1.0) -> socket.socket:
    """建一个绑定 IPv6 回环随机口的 UDP socket。"""
    sock = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    sock.bind(("::1", 0))
    sock.settimeout(timeout)
    return sock


@unittest.skipUnless(_ipv6_loopback_available(), "本机未启用 IPv6 回环")
class TestUdpRelayIpv6(unittest.TestCase):
    """UdpRelay 传入 host='::1' 时走 AF_INET6 双向转发与正常关闭。"""

    def setUp(self) -> None:
        self.sink = _ipv6_udp_socket()
        self.agent = _ipv6_udp_socket()
        self.relay: UdpRelay | None = None

    def tearDown(self) -> None:
        if self.relay is not None:
            self.relay.close()
        self.sink.close()
        self.agent.close()

    def test_forwards_both_directions_and_closes(self) -> None:
        relay = UdpRelay(
            listen_port=0,
            target_port=int(self.sink.getsockname()[1]),
            host="::1",
        )
        self.relay = relay
        relay.start()
        relay_addr = ("::1", relay.local_port)

        self.agent.sendto(b"ping6", relay_addr)
        data, _ = self.sink.recvfrom(4096)
        self.assertEqual(data, b"ping6")
        self.assertEqual(_wait_counter(relay, "forwarded_from_agent", 1), 1)
        agent_addr = relay.agent_addr
        self.assertIsNotNone(agent_addr)
        self.assertEqual(agent_addr[0], "::1")

        self.sink.sendto(b"pong6", relay_addr)
        reply, _ = self.agent.recvfrom(4096)
        self.assertEqual(reply, b"pong6")
        self.assertEqual(_wait_counter(relay, "forwarded_to_agent", 1), 1)

        relay.close()
        self.relay = None
        # close 可重复调用，socket 确实已关闭。
        relay.close()
        self.assertEqual(relay._sock.fileno(), -1)


if __name__ == "__main__":
    unittest.main()


if __name__ == "__main__":
    unittest.main()
