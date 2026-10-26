"""场景并行调度的单元测试：只允许资源集合完全不相交的场景并行。"""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

_PKG_ROOT = Path(__file__).resolve().parent.parent


def _load_harness():
    name = "red_cell_automatic_test_harness_parallel"
    spec = importlib.util.spec_from_file_location(name, _PKG_ROOT / "test.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


def _sel(*ids: str) -> list[tuple[str, Path]]:
    return [(sid, Path(f"{sid}_x.py")) for sid in ids]


class TestPlanBackgroundTrack(unittest.TestCase):
    def setUp(self) -> None:
        self.harness = _load_harness()

    def test_serial_when_jobs_is_one(self) -> None:
        self.assertEqual(self.harness.plan_background_track(_sel("01", "04"), 1), [])

    def test_operator_only_scenario_can_run_beside_deploy(self) -> None:
        planned = self.harness.plan_background_track(_sel("01", "04"), 2)
        self.assertEqual([sid for sid, _ in planned], ["01"])

    def test_rbac_conflict_stays_serial(self) -> None:
        # 01 和 12 都会改 operator 表，不能并行。
        self.assertEqual(self.harness.plan_background_track(_sel("01", "12"), 2), [])

    def test_protocol_probe_port_conflict_stays_serial(self) -> None:
        # 02 和 13 抢同一个 protocol_probe_port。
        self.assertEqual(self.harness.plan_background_track(_sel("13", "02"), 2), [])

    def test_full_run_has_no_safe_background_track(self) -> None:
        # 全量跑时 01 撞 12、13 撞 02，任何并行都是冲突，必须全部串行。
        all_ids = tuple(sorted(self.harness.SCENARIO_RESOURCES))
        self.assertEqual(self.harness.plan_background_track(_sel(*all_ids), 2), [])

    def test_unknown_scenario_forces_serial(self) -> None:
        self.assertEqual(self.harness.plan_background_track(_sel("01", "99"), 2), [])

    def test_background_track_limited_to_jobs_minus_one(self) -> None:
        planned = self.harness.plan_background_track(_sel("01", "13"), 2)
        self.assertEqual(len(planned), 1)


if __name__ == "__main__":
    unittest.main()
