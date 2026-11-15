"""lib/netem 的纯逻辑与命令拼装单测（不触网、不跑 tc）。

重点锁住两个曾经误判过的点：
1. `tc filter show` 把 u32 端口打成 8 位十六进制，断言必须两种写法都认。
2. 建连测速只收整行数字，报错文本与超时不能混进中位数。
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib import netem
from lib.wait import ScenarioFailed


class TestMedian(unittest.TestCase):
    """中位数对空样本与非空样本的行为。"""

    def test_empty_returns_zero(self) -> None:
        # 调用点已保证非空，空列表只作兜底，不能抛异常。
        self.assertEqual(netem.median([]), 0)

    def test_odd_count(self) -> None:
        self.assertEqual(netem.median([219, 17, 400]), 219)

    def test_even_count_averages_middle(self) -> None:
        self.assertEqual(netem.median([10, 20]), 15)


class TestMeasureConnectMs(unittest.TestCase):
    """靶机测速输出解析：只认整行十进制数字。"""

    def test_keeps_numbers_and_drops_noise(self) -> None:
        output = "17\nbash: connect: refuse\n219\n\n12 x\n"
        with patch.object(netem, "run_remote", return_value=output):
            samples = netem.measure_connect_ms(object(), "10.0.0.9", 19200, 3)
        self.assertEqual(samples, [17, 219])

    def test_empty_output_returns_empty(self) -> None:
        with patch.object(netem, "run_remote", return_value=""):
            samples = netem.measure_connect_ms(object(), "10.0.0.9", 19200, 3)
        self.assertEqual(samples, [])


class TestResolveIface(unittest.TestCase):
    """出口网卡名白名单校验，防止把报错文本拼进 tc 命令。"""

    def test_accepts_plain_device_name(self) -> None:
        with patch.object(netem, "run_remote", return_value="ens33\n"):
            self.assertEqual(netem.resolve_iface(object(), "ip", "10.0.0.9"), "ens33")

    def test_rejects_garbage(self) -> None:
        for bad in ("bad name!\n", "eth0;rm -rf /\n", "   \n"):
            with patch.object(netem, "run_remote", return_value=bad):
                self.assertIsNone(netem.resolve_iface(object(), "ip", "10.0.0.9"))


class TestArmWatchdog(unittest.TestCase):
    """看门狗 PID 回显解析。"""

    def test_parses_pid_marker(self) -> None:
        with patch.object(netem, "run_remote", return_value="RCTEST_WATCHDOG_PID:4321\n"):
            self.assertEqual(netem.arm_watchdog(object(), "tc", "ens33"), 4321)

    def test_missing_marker_returns_none(self) -> None:
        with patch.object(netem, "run_remote", return_value="\n"):
            self.assertIsNone(netem.arm_watchdog(object(), "tc", "ens33"))


class TestApplyImpairment(unittest.TestCase):
    """注入命令必须带端口级过滤，不能整口损伤把 SSH 拖死。"""

    def test_command_carries_port_filter_and_netem_params(self) -> None:
        seen: dict[str, object] = {}

        def fake(target, command, timeout=None):
            seen["command"] = command
            seen["timeout"] = timeout
            return ""

        with patch.object(netem, "run_remote", side_effect=fake):
            netem.apply_impairment(object(), "/usr/sbin/tc", "ens33", 19200)

        command = str(seen["command"])
        self.assertIn("root handle 1: prio", command)
        self.assertIn("parent 1:3 handle 30: netem delay 200ms loss 3%", command)
        self.assertIn("match ip dport 19200 0xffff", command)
        self.assertIn("flowid 1:3", command)
        self.assertEqual(seen["timeout"], netem.TC_TIMEOUT_SECS)


class TestAssertImpairment(unittest.TestCase):
    """注入校验：netem 三要素 + 端口（十进制 / tc 十六进制）。"""

    # tc 实际的 prio + netem 输出形态（省略无关计数器）。
    QDISC_OK = (
        "qdisc prio 1: root refcnt 2 bands 3 priomap 1 2 2 2 1 2 0 0 1 1 1 1 1 1 1 1\n"
        "qdisc netem 30: parent 1:3 limit 1000 delay 200ms loss 3% seed 1\n"
    )

    def _call(self, qdisc: str, filters: str) -> None:
        with patch.object(netem, "show_qdisc", return_value=qdisc):
            with patch.object(netem, "run_remote", return_value=filters):
                netem.assert_impairment(object(), "tc", "ens33", 19200)

    def test_accepts_decimal_port(self) -> None:
        self._call(self.QDISC_OK, "match 19200/0xffff at 16\n")

    def test_accepts_tc_hex_port(self) -> None:
        # 19200 = 0x4b00；tc 打印成 00004b00/0000ffff。
        self._call(self.QDISC_OK, "match 00004b00/0000ffff at 20\n")

    def test_rejects_other_port(self) -> None:
        with self.assertRaises(ScenarioFailed):
            self._call(self.QDISC_OK, "match 00001f90/0000ffff at 20\n")

    def test_rejects_missing_netem(self) -> None:
        with self.assertRaises(ScenarioFailed):
            self._call("qdisc prio 1: root refcnt 2 bands 3 priomap\n", "match 00004b00/0000ffff\n")

    def test_rejects_wrong_delay(self) -> None:
        with self.assertRaises(ScenarioFailed):
            self._call(self.QDISC_OK.replace("200ms", "50ms"), "match 00004b00/0000ffff\n")


class TestConstants(unittest.TestCase):
    """常量之间的自洽性，避免改一个忘另一个。"""

    def test_netem_band_belongs_to_prio_root(self) -> None:
        self.assertTrue(netem.NETEM_BAND.startswith(netem.PRIO_HANDLE))

    def test_threshold_below_injected_delay(self) -> None:
        # 阈值必须低于注入延迟，否则永远判不过。
        self.assertLess(netem.IMPAIR_MIN_DELTA_MS, netem.IMPAIR_DELAY_MS)

    def test_port_mask_covers_16_bits(self) -> None:
        self.assertEqual(int(netem.PORT_MASK, 16), 0xFFFF)


if __name__ == "__main__":
    unittest.main()