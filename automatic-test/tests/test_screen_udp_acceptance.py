"""screen_udp_acceptance 解析当前 core `screen frame sink stats` 日志格式的回归测试。"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

_PKG_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_PKG_ROOT))

import screen_udp_acceptance as acceptance  # noqa: E402


SINK_LOG = "\n".join(
    [
        '{"timestamp":"2026-12-25T04:14:48.186124Z","level":"INFO","fields":'
        '{"message":"screen frame sink stats","agent_id":"3689200187",'
        '"received":200,"stored":186,"malformed":0,"fps":37.04}}',
        '{"timestamp":"2026-12-25T04:14:53.193729Z","level":"INFO","fields":'
        '{"message":"screen frame sink stats","agent_id":"3689200187",'
        '"received":419,"stored":400,"malformed":0,"fps":42.73}}',
    ]
)


class TestScreenFrameSinkStats(unittest.TestCase):
    def test_frame_sink_stats_supply_fps_fallback(self) -> None:
        snapshots, _events = acceptance.parse_log_text(SINK_LOG, "3689200187")
        self.assertEqual(len(snapshots), 2)
        result = acceptance.build_result({"mode": "parse"}, snapshots, [])
        summary = result["summary"]
        self.assertEqual(summary["hub_snapshot_count"], 2)
        self.assertAlmostEqual(float(summary["avg_fps"]), (37.04 + 42.73) / 2, places=2)
        self.assertEqual(summary["fps_source"], "hub")
        self.assertIsNone(summary["drop_rate"])
        self.assertEqual(summary["drop_rate_source"], "unavailable")
        self.assertEqual(result["verdict"]["status"], "PASS")

    def test_other_agent_sink_stats_are_filtered_out(self) -> None:
        snapshots, _events = acceptance.parse_log_text(SINK_LOG, "1111111111")
        self.assertEqual(snapshots, [])


if __name__ == "__main__":
    unittest.main()
