"""场景 39（纯 IPv6 屏幕 UDP）的纯逻辑单测。

不拉起 SmartLink / Specter，只校验场景模块的元数据与日志/地址判定函数，
避免纯 IPv6 场景自身的逻辑错误被环境问题掩盖。
"""

from __future__ import annotations

import base64
import importlib.util
import json
import sys
import unittest
from pathlib import Path

_PKG_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_PKG_ROOT))

from lib.screen_udp_probe import screen_payload  # noqa: E402

_SCENARIO_PATH = _PKG_ROOT / "scenarios" / "39_screen_udp_ipv6.py"
_spec = importlib.util.spec_from_file_location("scenario_39", _SCENARIO_PATH)
assert _spec is not None and _spec.loader is not None
scenario = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(scenario)


class TestScenario39Metadata(unittest.TestCase):
    def test_windows_required_and_description(self) -> None:
        self.assertTrue(scenario.WINDOWS_REQUIRED)
        self.assertEqual(scenario.DESCRIPTION, "纯 IPv6 回连 + 屏幕 UDP 出帧端到端验证")

    def test_uses_ipv6_loopback_constants(self) -> None:
        self.assertEqual(scenario._LOCAL_HOST, "::1")
        self.assertEqual(scenario._HOST_BIND, "::")

    def test_payload_encodes_ipv6_host(self) -> None:
        raw = base64.b64decode(screen_payload("::1", 2607))
        self.assertEqual(raw[0], 1)
        self.assertEqual((raw[1] << 8) | raw[2], 2607)
        self.assertEqual(raw[3], len("::1"))
        self.assertEqual(raw[4:].decode("utf-8"), "::1")


class TestChannelPeerParsing(unittest.TestCase):
    def test_extracts_peer_from_channel_established_line(self) -> None:
        line = json.dumps(
            {
                "fields": {
                    "message": "screen udp channel established",
                    "agent_id": "1234",
                    "peer": "[::1]:2607",
                }
            }
        )
        self.assertEqual(scenario._channel_peer_from_line(line), "[::1]:2607")

    def test_ignores_other_messages_and_bad_json(self) -> None:
        other = json.dumps({"fields": {"message": "screen frame sink stats"}})
        self.assertIsNone(scenario._channel_peer_from_line(other))
        self.assertIsNone(scenario._channel_peer_from_line("{broken"))

    def test_missing_peer_field_returns_empty_string(self) -> None:
        line = json.dumps({"fields": {"message": "screen udp channel established"}})
        self.assertEqual(scenario._channel_peer_from_line(line), "")

    def test_ipv6_loopback_peer_predicate(self) -> None:
        self.assertTrue(scenario._is_ipv6_loopback_peer("[::1]:2607"))
        self.assertFalse(scenario._is_ipv6_loopback_peer("127.0.0.1:2607"))
        self.assertFalse(scenario._is_ipv6_loopback_peer("[::1]:"))
        self.assertFalse(scenario._is_ipv6_loopback_peer("[::1]:notaport"))
        self.assertFalse(scenario._is_ipv6_loopback_peer("[::1]:70000"))
        self.assertFalse(scenario._is_ipv6_loopback_peer("[fe80::1]:2607"))


if __name__ == "__main__":
    unittest.main()
