"""
Unit tests for lib.failure_diagnostics.

v2 是单进程单二进制：诊断上报只依赖 ``env`` 配置快照与进程日志，
不再有 CLI 客户端，因此这里不 patch 任何 HTTP/CLI 调用。
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.failure_diagnostics import (
    _build_agent_state,
    _build_app_state,
    _build_timeline,
    build_failure_diagnostic_report,
    capture_server_logs,
    create_run_dir,
    tail_text_file,
    write_run_summary,
    write_scenario_diag_bundle,
    write_scenario_failure_file,
)


def _make_ctx(env: dict | None = None) -> SimpleNamespace:
    """构造最小 DiagnosticContext：v2 只需要 env 配置快照。"""
    return SimpleNamespace(env=env or {})


class TestTailTextFile(unittest.TestCase):
    def test_empty_file(self) -> None:
        p = Path(self._tmp()) / "e.txt"
        p.write_text("", encoding="utf-8")
        self.assertEqual(tail_text_file(p, 5), "")

    def test_respects_max_lines(self) -> None:
        p = Path(self._tmp()) / "lines.txt"
        p.write_text("a\nb\nc\nd\n", encoding="utf-8")
        out = tail_text_file(p, 2)
        self.assertEqual(out, "c\nd\n")

    def test_missing_file_message(self) -> None:
        p = Path("/nonexistent/path/that/does/not/exist.txt")
        out = tail_text_file(p, 3)
        self.assertIn("could not read log file", out)

    def _tmp(self) -> str:
        import tempfile

        return tempfile.mkdtemp()


class TestCaptureServerLogs(unittest.TestCase):
    def test_reads_app_log_file(self) -> None:
        import tempfile

        d = tempfile.mkdtemp()
        lf = Path(d) / "srv.log"
        lf.write_text("line1\nline2\n", encoding="utf-8")
        ctx = _make_ctx({"app": {"log_file": str(lf)}})
        out = capture_server_logs(ctx, lines=10)
        self.assertIn("line2", out)

    def test_legacy_teamserver_key_still_read(self) -> None:
        import tempfile

        d = tempfile.mkdtemp()
        lf = Path(d) / "srv.log"
        lf.write_text("legacy line\n", encoding="utf-8")
        ctx = _make_ctx({"teamserver": {"log_file": str(lf)}})
        self.assertIn("legacy line", capture_server_logs(ctx, lines=10))

    def test_missing_path_reports_location(self) -> None:
        ctx = _make_ctx({"app": {"log_file": "/nonexistent/smartlink.log"}})
        out = capture_server_logs(ctx)
        self.assertIn("does not exist", out)

    def test_no_log_file_returns_v2_hint(self) -> None:
        out = capture_server_logs(_make_ctx({}))
        self.assertIn("no log file configured", out)

    def test_non_dict_env_sections_are_tolerated(self) -> None:
        ctx = _make_ctx({"app": "not-a-dict"})
        self.assertIn("no log file configured", capture_server_logs(ctx))


class TestBuildFailureDiagnosticReport(unittest.TestCase):
    def test_includes_sections_and_exception(self) -> None:
        ctx = _make_ctx()

        text = build_failure_diagnostic_report(
            ctx, "99", "Test scenario", ValueError("boom"),
        )

        self.assertIn("=== EXCEPTION ===", text)
        self.assertIn("ValueError: boom", text)
        self.assertIn("=== APP LOG TAIL ===", text)
        self.assertIn("=== ACTIVE AGENTS ===", text)
        self.assertIn("=== LISTENERS ===", text)
        self.assertIn("=== REQUEST DIAGNOSTICS ===", text)
        self.assertIn("=== AUDIT TRAIL ===", text)
        self.assertIn("SmartLink v2", text)

    def test_v2_hints_name_evidence_sources(self) -> None:
        text = build_failure_diagnostic_report(
            _make_ctx(), "01", "t", RuntimeError("x"),
        )
        self.assertIn("ts_agents", text)
        self.assertIn("audit_log", text)

    def test_log_tail_appears_in_report(self) -> None:
        import tempfile

        d = tempfile.mkdtemp()
        lf = Path(d) / "srv.log"
        lf.write_text("handshake ok\n", encoding="utf-8")
        text = build_failure_diagnostic_report(
            _make_ctx({"app": {"log_file": str(lf)}}), "01", "t", RuntimeError("x"),
        )
        self.assertIn("handshake ok", text)

    def test_includes_scenario_pass_and_harness_tails_when_given(self) -> None:
        ctx = _make_ctx()

        text = build_failure_diagnostic_report(
            ctx,
            "08",
            "Screenshot matrix",
            RuntimeError("loot wait"),
            scenario_active_pass="specter",
            scenario_stdout_tail="  [specter][wait] screenshot loot\n",
            scenario_stderr_tail="side note\n",
        )

        self.assertIn("=== SCENARIO CONTEXT ===", text)
        self.assertIn("Active agent pass: specter", text)
        self.assertIn("=== SCENARIO STDOUT TAIL (harness) ===", text)
        self.assertIn("[specter][wait] screenshot loot", text)
        self.assertIn("=== SCENARIO STDERR TAIL (harness) ===", text)
        self.assertIn("side note", text)
        self.assertIn("=== EXCEPTION ===", text)
        self.assertLess(text.index("=== SCENARIO CONTEXT ==="), text.index("=== EXCEPTION ==="))

    def test_harness_stdout_tail_respects_max_chars(self) -> None:
        blob = "a" * 50

        text = build_failure_diagnostic_report(
            _make_ctx(),
            "01",
            "t",
            ValueError("x"),
            scenario_stdout_tail=blob,
            harness_output_max_chars=10,
        )

        pos = text.find("=== SCENARIO STDOUT TAIL (harness) ===")
        self.assertGreaterEqual(pos, 0)
        tail_section = text[pos : pos + 200]
        self.assertIn("a" * 10, tail_section)
        self.assertNotIn("a" * 11, tail_section)


class TestCreateRunDir(unittest.TestCase):
    def test_creates_run_dir_with_expected_structure(self) -> None:
        import tempfile

        root = Path(tempfile.mkdtemp())
        run_dir = create_run_dir(root)
        self.assertTrue(run_dir.is_dir())
        self.assertIn("test-results", run_dir.parts)
        self.assertRegex(run_dir.name, r"^run_\d{6}_[0-9a-f]{8}$")

    def test_latest_symlink_points_to_run_dir(self) -> None:
        import tempfile

        root = Path(tempfile.mkdtemp())
        run_dir = create_run_dir(root)
        latest = root / "test-results" / "latest"
        # 未提权 Windows 无法创建 symlink，会自动退化为目录联接；两者都能
        # 让运行结果通过 latest/ 路径访问。
        is_link = latest.is_symlink() or getattr(latest, "is_junction", lambda: False)()
        self.assertTrue(is_link or latest.is_file())
        if is_link:
            self.assertEqual(latest.resolve(), run_dir.resolve())
        else:
            self.assertEqual(Path(latest.read_text(encoding="utf-8")).resolve(), run_dir.resolve())

    def test_second_run_updates_latest(self) -> None:
        import tempfile
        import time

        root = Path(tempfile.mkdtemp())
        run1 = create_run_dir(root)
        time.sleep(0.01)
        run2 = create_run_dir(root)
        self.assertNotEqual(run1, run2)
        latest = root / "test-results" / "latest"
        self.assertEqual(latest.resolve(), run2.resolve())


class TestWriteScenarioFailureFile(unittest.TestCase):
    def test_creates_file_in_run_dir(self) -> None:
        import tempfile

        run_dir = Path(tempfile.mkdtemp()) / "test-results" / "2026-04-25" / "run_120000_abcd1234"
        text = "hello\n"
        p = write_scenario_failure_file(run_dir, "04", text)
        self.assertTrue(p.is_file())
        self.assertEqual(p.read_text(encoding="utf-8"), text)
        self.assertRegex(p.name, r"scenario_04_failure\.txt")
        self.assertEqual(p.parent, run_dir)


# ── v2 诊断包：只有 env + 日志，不再 patch CLI ──────────────────────────────


class TestBuildAgentState(unittest.TestCase):
    def test_returns_placeholder_with_note(self) -> None:
        result = _build_agent_state(_make_ctx())
        self.assertEqual(result["agents"], [])
        self.assertIn("note", result)
        self.assertIn("ts_agents", result["note"])
        self.assertIn("captured_at", result)


class TestBuildAppState(unittest.TestCase):
    def test_contains_process_and_log_tail(self) -> None:
        import tempfile

        d = tempfile.mkdtemp()
        lf = Path(d) / "srv.log"
        lf.write_text("boot ok\n", encoding="utf-8")
        result = _build_app_state(_make_ctx({"app": {"log_file": str(lf)}}))
        self.assertEqual(result["log_file"], str(lf))
        self.assertIn("SmartLink.exe", result["process"])
        self.assertIn("boot ok", result["server_log_tail"])
        self.assertIn("captured_at", result)

    def test_without_log_file_keeps_hint(self) -> None:
        result = _build_app_state(_make_ctx())
        self.assertIsNone(result["log_file"])
        self.assertIn("no log file configured", result["server_log_tail"])


class TestBuildTimeline(unittest.TestCase):
    def test_audit_entries_appear(self) -> None:
        audit = [
            {"ts": "2026-04-30T10:00:00Z", "action": "agent.registered", "agent_id": "BEEF"},
        ]
        timeline = _build_timeline(audit, "", None, None)
        self.assertIn("[AUDIT]", timeline)
        self.assertIn("agent.registered", timeline)
        self.assertIn("BEEF", timeline)

    def test_server_log_appears(self) -> None:
        timeline = _build_timeline([], "2026-04-30T10:00:01Z  hello server\n", None, None)
        self.assertIn("[SERVER]", timeline)
        self.assertIn("hello server", timeline)

    def test_harness_stdout_appended(self) -> None:
        timeline = _build_timeline([], "", "harness output line", None)
        self.assertIn("HARNESS STDOUT", timeline)
        self.assertIn("harness output line", timeline)

    def test_harness_stderr_appended(self) -> None:
        timeline = _build_timeline([], "", None, "error output")
        self.assertIn("HARNESS STDERR", timeline)
        self.assertIn("error output", timeline)

    def test_chronological_sort(self) -> None:
        audit = [
            {"ts": "2026-04-30T10:00:02Z", "action": "b"},
            {"ts": "2026-04-30T10:00:01Z", "action": "a"},
        ]
        timeline = _build_timeline(audit, "", None, None)
        pos_a = timeline.find("action=a")
        pos_b = timeline.find("action=b")
        self.assertLess(pos_a, pos_b, "Earlier timestamp must appear first")

    def test_empty_inputs(self) -> None:
        timeline = _build_timeline([], "", None, None)
        self.assertIn("TIMELINE", timeline)


class TestWriteScenarioDiagBundle(unittest.TestCase):
    def _make_run_dir(self) -> Path:
        import tempfile
        return Path(tempfile.mkdtemp()) / "test-results" / "2026-04-30" / "run_100000_abcd1234"

    def test_creates_diag_dir_with_four_artifacts(self) -> None:
        run_dir = self._make_run_dir()
        diag_dir = write_scenario_diag_bundle(run_dir, "04", _make_ctx())

        self.assertTrue(diag_dir.is_dir())
        self.assertRegex(diag_dir.name, r"^scenario_04_diag$")
        for artifact in ("agent_state.json", "app_state.json", "timeline.txt", "last_packets.bin"):
            p = diag_dir / artifact
            self.assertTrue(p.exists(), f"{artifact} must exist")

    def test_agent_state_json_is_valid(self) -> None:
        run_dir = self._make_run_dir()
        diag_dir = write_scenario_diag_bundle(run_dir, "07", _make_ctx())
        data = json.loads((diag_dir / "agent_state.json").read_text(encoding="utf-8"))
        self.assertIn("agents", data)
        self.assertEqual(data["agents"], [])

    def test_app_state_json_is_valid(self) -> None:
        run_dir = self._make_run_dir()
        diag_dir = write_scenario_diag_bundle(run_dir, "07", _make_ctx())
        data = json.loads((diag_dir / "app_state.json").read_text(encoding="utf-8"))
        self.assertIn("process", data)
        self.assertIn("log_file", data)
        self.assertIn("server_log_tail", data)

    def test_timeline_includes_harness_streams(self) -> None:
        run_dir = self._make_run_dir()
        diag_dir = write_scenario_diag_bundle(
            run_dir, "04", _make_ctx(),
            harness_stdout="stdout line\n",
            harness_stderr="stderr line\n",
        )
        timeline = (diag_dir / "timeline.txt").read_text(encoding="utf-8")
        self.assertIn("stdout line", timeline)
        self.assertIn("stderr line", timeline)

    def test_last_packets_bin_is_empty(self) -> None:
        run_dir = self._make_run_dir()
        diag_dir = write_scenario_diag_bundle(run_dir, "04", _make_ctx())
        self.assertEqual((diag_dir / "last_packets.bin").read_bytes(), b"")

    def test_existing_failure_file_unchanged(self) -> None:
        """Diag bundle must not overwrite the scenario_NN_failure.txt."""
        import tempfile
        run_dir = Path(tempfile.mkdtemp()) / "run"
        run_dir.mkdir(parents=True)
        failure_file = run_dir / "scenario_04_failure.txt"
        failure_file.write_text("original failure text\n", encoding="utf-8")
        write_scenario_diag_bundle(run_dir, "04", _make_ctx())
        self.assertEqual(failure_file.read_text(encoding="utf-8"), "original failure text\n")


class TestWriteRunSummary(unittest.TestCase):
    """run_summary.json 落盘断言：空目录/写盘失败不得被误判通过。"""

    def test_writes_valid_summary_with_scenarios(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            run_dir = Path(d)
            path = write_run_summary(
                run_dir,
                finished_at="2026-11-10T00:00:00+0000",
                passed=2,
                failed=0,
                skipped=1,
                total=3,
                windows_wfp_degraded=False,
                scenarios=[
                    {"scenario": "sc01", "track": "serial", "outcome": "passed", "report": None},
                ],
            )
            # 文件必须落盘，且 scenarios 字段是列表
            self.assertTrue(path.is_file())
            reloaded = json.loads(path.read_text(encoding="utf-8"))
            self.assertIsInstance(reloaded.get("scenarios"), list)
            self.assertEqual(reloaded["total"], 3)
            self.assertEqual(reloaded["passed"], 2)

    def test_oserror_not_silently_swallowed(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            run_dir = Path(d)
            # 让 write_text 抛 OSError，模拟磁盘满/权限问题：
            # 旧收尾段会静默吞掉该异常并仍判“通过”，留下空目录。
            # 修复后该异常必须上抛（write_run_summary 不捕获 OSError），
            # 由调用方 test.py 转成 sys.exit(1)，杜绝空目录误判通过。
            real_write = Path.write_text

            def _boom(self, data, encoding="utf-8"):
                if self.name.endswith("run_summary.json"):
                    raise OSError("disk full")
                return real_write(self, data, encoding)

            with patch.object(Path, "write_text", _boom):
                with self.assertRaises(OSError):
                    write_run_summary(
                        run_dir,
                        finished_at="2026-11-10T00:00:00+0000",
                        passed=0,
                        failed=0,
                        skipped=0,
                        total=0,
                        windows_wfp_degraded=False,
                        scenarios=[],
                    )



if __name__ == "__main__":
    unittest.main()
