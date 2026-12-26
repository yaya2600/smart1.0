"""soak_test.py 命令行参数校验与场景 40 委托逻辑单测。"""

from __future__ import annotations

import io
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import MagicMock, patch

_PKG_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_PKG_ROOT))

import soak_test  # noqa: E402


class TestSoakCli(unittest.TestCase):
    def test_default_duration_is_30_minutes(self) -> None:
        args = soak_test.build_arg_parser().parse_args([])
        settings = soak_test.settings_from_args(args)
        self.assertEqual(settings.duration_minutes, 30.0)
        self.assertEqual(settings.sample_interval_minutes, 1.0)
        self.assertEqual(settings.disconnect_minutes, 5.0)
        self.assertEqual(settings.view_toggle_minutes, 5.0)

    def test_invalid_duration_or_interval_returns_2(self) -> None:
        stderr = io.StringIO()
        with patch("sys.stderr", stderr):
            self.assertEqual(soak_test.main(["--duration-minutes", "0"]), 2)
            self.assertEqual(
                soak_test.main(["--disconnect-seconds", "30"]),
                2,
            )
        self.assertIn("--duration-minutes", stderr.getvalue())

    def test_dry_run_prints_plan_without_spawning(self) -> None:
        out = io.StringIO()
        with redirect_stdout(out):
            code = soak_test.main(["--dry-run", "--duration-minutes", "0.5"])
        self.assertEqual(code, 0)
        text = out.getvalue()
        self.assertIn("duration_minutes = 0.5", text)
        self.assertIn("--scenario 40", text)
        self.assertIn("判定阈值", text)

    def test_build_argv_and_env(self) -> None:
        args = soak_test.build_arg_parser().parse_args(
            [
                "--duration-minutes",
                "1",
                "--app-path",
                "C:/x/SmartLink.exe",
                "--app-profile",
                "profiles/test.yaotl",
            ]
        )
        argv = soak_test.build_test_py_argv(args)
        self.assertIn("--scenario", argv)
        self.assertIn("40", argv)
        self.assertIn("--skip-unit", argv)
        self.assertTrue(any(str(arg).replace("\\", "/").endswith("SmartLink.exe") for arg in argv))
        settings = soak_test.settings_from_args(args)
        env = soak_test.build_child_env(settings, "python soak_test.py --duration-minutes 1")
        self.assertEqual(env["SMARTLINK_SOAK_DURATION_MINUTES"], "1.0")
        self.assertEqual(env["SMARTLINK_SOAK_SAMPLE_INTERVAL_MINUTES"], "1.0")
        self.assertEqual(env["SMARTLINK_SOAK_COMMAND"], "python soak_test.py --duration-minutes 1")

    @patch("soak_test.subprocess.run")
    def test_main_delegates_to_test_py_scenario_40(self, mock_run: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=0)
        code = soak_test.main(
            [
                "--duration-minutes",
                "0.2",
                "--sample-interval-minutes",
                "0.05",
                "--out",
                "C:/tmp/soak-smoke",
            ]
        )
        self.assertEqual(code, 0)
        called_argv = mock_run.call_args.args[0]
        self.assertIn("40", called_argv)
        called_env = mock_run.call_args.kwargs["env"]
        self.assertEqual(called_env["SMARTLINK_SOAK_DURATION_MINUTES"], "0.2")
        self.assertEqual(called_env["SMARTLINK_SOAK_OUT"], "C:/tmp/soak-smoke")
        self.assertIn("soak_test.py", called_env["SMARTLINK_SOAK_COMMAND"])

    @patch("soak_test.subprocess.run")
    def test_main_propagates_scenario_exit_code(self, mock_run: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=1)
        self.assertEqual(soak_test.main(["--duration-minutes", "0.2"]), 1)


if __name__ == "__main__":
    unittest.main()
