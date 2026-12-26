"""长跑场景元数据 / 排除规则与屏幕会话夹具纯逻辑单测。"""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path
from unittest.mock import MagicMock

_PKG_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_PKG_ROOT))

from lib.screen_session import ScreenSessionSettings  # noqa: E402
from lib.wait import ScenarioFailed  # noqa: E402


def _load_harness():
    name = "red_cell_automatic_test_harness_longrun"
    spec = importlib.util.spec_from_file_location(name, _PKG_ROOT / "test.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


def _load_scenario(filename: str, name: str):
    spec = importlib.util.spec_from_file_location(name, _PKG_ROOT / "scenarios" / filename)
    mod = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


class TestLongRunningFlags(unittest.TestCase):
    def setUp(self) -> None:
        self.harness = _load_harness()

    def test_real_long_running_scenarios_are_flagged(self) -> None:
        scenarios = self.harness.discover_scenarios()
        self.assertIn("40", scenarios)
        self.assertIn("41", scenarios)
        self.assertTrue(self.harness._scenario_long_running(scenarios["40"]))
        self.assertTrue(self.harness._scenario_long_running(scenarios["41"]))
        self.assertFalse(self.harness._scenario_long_running(scenarios["37"]))

    def test_scenario_metadata(self) -> None:
        soak = _load_scenario("40_screen_soak.py", "scenario_40_soak")
        m1 = _load_scenario("41_m1_impairment_acceptance.py", "scenario_41_m1")
        for module in (soak, m1):
            self.assertTrue(module.WINDOWS_REQUIRED)
            self.assertTrue(module.LONG_RUNNING)
            self.assertTrue(module.DESCRIPTION)
        self.assertIn("30 分钟", soak.DESCRIPTION)
        self.assertIn("M1", m1.DESCRIPTION)


class TestScreenSessionPure(unittest.TestCase):
    def test_settings_derives_bootstrap_prefix(self) -> None:
        settings = ScreenSessionSettings(log_prefix="master-soak")
        self.assertEqual(settings.bootstrap_log_prefix, "boot-master-soak")
        self.assertFalse(settings.bootstrap_log_prefix.startswith(settings.log_prefix))
        custom = ScreenSessionSettings(log_prefix="x", bootstrap_log_prefix="boot")
        self.assertEqual(custom.bootstrap_log_prefix, "boot")

    def test_alive_guard_detects_exited_processes(self) -> None:
        from lib.screen_session import ScreenSession
        from lib.screen_udp_probe import UdpRelay

        relay = UdpRelay(listen_port=0, target_port=1)
        try:
            session = ScreenSession(
                ctx=MagicMock(),
                settings=ScreenSessionSettings(log_prefix="master-x"),
                relay=relay,
                run_dir=Path("."),
                log_dir=Path("."),
                db_path=Path("x.sqlite"),
                temp_profile=Path("p.yaotl"),
                listener_port=19200,
                cdp_runner=("python", Path("invoke_cdp.py")),
            )
            session.app_proc = MagicMock()
            session.app_proc.poll.return_value = None
            session.agent_proc = MagicMock()
            session.agent_proc.poll.return_value = None
            session.alive_guard()
            session.agent_proc.poll.return_value = 7
            with self.assertRaises(ScenarioFailed) as ctx:
                session.alive_guard()
            self.assertIn("Specter 提前退出", str(ctx.exception))
        finally:
            relay.close()


if __name__ == "__main__":
    unittest.main()
