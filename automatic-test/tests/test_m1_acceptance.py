"""M1 损伤链路自动验收入口单测：参数、帧汇补充、报告 enrich 与 CLI 委托。"""

from __future__ import annotations

import csv
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import MagicMock, patch

_PKG_ROOT = Path(__file__).resolve().parent.parent
if str(_PKG_ROOT) not in sys.path:
    sys.path.insert(0, str(_PKG_ROOT))

from lib import m1_acceptance as m1  # noqa: E402
from lib.soak_monitor import SoakSample  # noqa: E402
from lib.soak_report import SoakThresholds, analyze_samples  # noqa: E402
import m1_acceptance as m1_cli  # noqa: E402

SINK_LINES = [
    '{"timestamp":"2026-12-26T04:00:00.000000Z","level":"INFO","fields":'
    '{"message":"screen frame sink stats","agent_id":"1234",'
    '"received":200,"stored":186,"malformed":0,"fps":37.04}}',
    '{"timestamp":"2026-12-26T04:00:05.000000Z","level":"INFO","fields":'
    '{"message":"screen frame sink stats","agent_id":"1234",'
    '"received":419,"stored":400,"malformed":1,"fps":42.73}}',
]
SINK_TEXT = "\n".join(SINK_LINES)


def _stable_samples(count: int = 8) -> list[SoakSample]:
    samples = []
    for i in range(count):
        samples.append(
            SoakSample(
                sample_index=i + 1,
                elapsed_seconds=i * 60.0,
                wall_time=f"2026-12-26T04:0{i}:00+0800",
                pid=1234,
                rss_mb=200.0 + (i % 2),
                private_mb=180.0,
                handles=400 + (i % 2) * 2,
                gdi_objects=20 + (i % 2),
                user_objects=30 + (i % 2),
                sqlite_bytes=4 * 1024 * 1024,
                sqlite_wal_bytes=1024,
                fps=38.0,
                peer_dead=0,
            )
        )
    return samples


def _meta(**overrides) -> dict:
    settings = m1.M1Settings()
    meta = m1.build_m1_meta(
        settings=settings,
        command="python automatic-test/m1_acceptance.py --duration-minutes 10",
        agent_id="1234",
        profile="profiles/autotest.yaotl",
        log_path="C:/run/logs/master-m1.log",
        platform="Windows",
        width=1920,
        height=1080,
        fps=30,
        actual_duration_seconds=600.0,
    )
    meta.update(overrides)
    return meta


class TestM1Settings(unittest.TestCase):
    def test_defaults_are_10_minutes_and_3_percent_loss(self) -> None:
        settings = m1.M1Settings()
        self.assertEqual(settings.duration_minutes, 10.0)
        self.assertEqual(settings.sample_interval_minutes, 1.0)
        self.assertEqual(settings.impair_delay_ms, 100.0)
        self.assertEqual(settings.impair_jitter_ms, 20.0)
        self.assertEqual(settings.impair_loss, 0.03)
        self.assertEqual(settings.impair_seed, 37)
        m1.validate_m1_settings(settings)

    def test_rejects_invalid_values(self) -> None:
        bad_settings = [
            m1.M1Settings(duration_minutes=0),
            m1.M1Settings(duration_minutes=float("inf")),
            m1.M1Settings(sample_interval_minutes=0),
            m1.M1Settings(impair_delay_ms=-1),
            m1.M1Settings(impair_jitter_ms=-1),
            m1.M1Settings(impair_loss=1.5),
            m1.M1Settings(impair_loss=-0.1),
            m1.M1Settings(impair_seed=True),  # type: ignore[arg-type]
        ]
        for settings in bad_settings:
            with self.assertRaises(ValueError, msg=str(settings)):
                m1.validate_m1_settings(settings)

    def test_env_roundtrip_and_invalid(self) -> None:
        settings = m1.M1Settings(
            duration_minutes=0.2,
            sample_interval_minutes=0.05,
            impair_delay_ms=50.0,
            impair_jitter_ms=5.0,
            impair_loss=0.01,
            impair_seed=7,
            out_dir="C:/tmp/m1",
        )
        env = m1.settings_to_env(settings)
        self.assertEqual(m1.settings_from_env(env), settings)
        with self.assertRaises(ValueError):
            m1.settings_from_env({"SMARTLINK_M1_IMPAIR_LOSS": "nope"})
        with self.assertRaises(ValueError):
            m1.settings_from_env({"SMARTLINK_M1_IMPAIR_SEED": "1.5"})

    def test_describe_impairment_states_rtt_and_loss(self) -> None:
        text = m1.describe_impairment(m1.M1Settings())
        self.assertIn("delay=100ms±20ms", text)
        self.assertIn("约 200ms RTT", text)
        self.assertIn("loss=3%", text)
        self.assertIn("seed=37", text)


class TestFrameSinkSupplement(unittest.TestCase):
    def setUp(self) -> None:
        self.acceptance = m1.load_acceptance_module()

    def test_computes_deltas_and_proxy(self) -> None:
        snapshots, _events = self.acceptance.parse_log_text(SINK_TEXT, "1234")
        supplement = m1.frame_sink_supplement(snapshots)
        assert supplement is not None
        self.assertEqual(supplement["snapshot_count"], 2)
        self.assertEqual(supplement["received_delta"], 219)
        self.assertEqual(supplement["stored_delta"], 214)
        self.assertEqual(supplement["malformed_delta"], 1)
        self.assertAlmostEqual(supplement["sink_drop_proxy"], 5 / 219)
        self.assertEqual(supplement["received_last"], 419)

    def test_returns_none_when_insufficient_rows(self) -> None:
        one = "\n".join(SINK_LINES[:1])
        snapshots, _ = self.acceptance.parse_log_text(one, "1234")
        self.assertIsNone(m1.frame_sink_supplement(snapshots))
        self.assertIsNone(m1.frame_sink_supplement([]))

    def test_ignores_non_sink_snapshots(self) -> None:
        snapshots = [
            {"fields": {"frames_delivered": 10, "frames_dropped": 1}},
            {"fields": {"frames_delivered": 20, "frames_dropped": 2}},
        ]
        self.assertIsNone(m1.frame_sink_supplement(snapshots))


class TestEnrichAndReport(unittest.TestCase):
    def setUp(self) -> None:
        self.acceptance = m1.load_acceptance_module()
        snapshots, events = self.acceptance.parse_log_text(SINK_TEXT, "1234")
        self.result = self.acceptance.build_result(_meta(), snapshots, events)
        self.samples = _stable_samples()
        self.resource_analysis = analyze_samples(
            self.samples, SoakThresholds(), require_windows_metrics=True
        )
        self.supplement = m1.frame_sink_supplement(snapshots)

    def test_enrich_keeps_pass_when_drops_injected(self) -> None:
        self.assertEqual(self.result["verdict"]["status"], "PASS")
        enriched = m1.enrich_m1_result(
            self.result,
            resource_analysis=self.resource_analysis,
            supplement=self.supplement,
            samples=self.samples,
            relay_dropped=12,
        )
        self.assertEqual(enriched["verdict"]["status"], "PASS")
        self.assertEqual(len(enriched["samples"]), 8)
        self.assertEqual(enriched["resources"]["verdict"]["status"], "PASS")

    def test_enrich_fails_when_no_drops_injected(self) -> None:
        enriched = m1.enrich_m1_result(
            self.result,
            resource_analysis=self.resource_analysis,
            supplement=self.supplement,
            samples=self.samples,
            relay_dropped=0,
        )
        self.assertEqual(enriched["verdict"]["status"], "FAIL")
        self.assertIn("没有触发注入丢包", " ".join(enriched["verdict"]["reasons"]))

    def test_resource_failure_becomes_warning_not_m1_failure(self) -> None:
        leaky = []
        for i in range(8):
            leaky.append(
                SoakSample(
                    sample_index=i + 1,
                    elapsed_seconds=i * 60.0,
                    wall_time="t",
                    rss_mb=200.0 + i * 4.0,
                    handles=400,
                    gdi_objects=20,
                    user_objects=30,
                    sqlite_bytes=4 * 1024 * 1024,
                )
            )
        leak_analysis = analyze_samples(
            leaky, SoakThresholds(), require_windows_metrics=True, check_fps=False, peer_dead_fatal=False
        )
        self.assertEqual(leak_analysis["verdict"]["status"], "FAIL")
        enriched = m1.enrich_m1_result(
            self.result,
            resource_analysis=leak_analysis,
            supplement=self.supplement,
            samples=leaky,
            relay_dropped=9,
        )
        self.assertEqual(enriched["verdict"]["status"], "PASS")
        self.assertTrue(any("资源趋势告警" in w for w in enriched["verdict"]["warnings"]))

    def test_markdown_and_reports_include_required_sections(self) -> None:
        enriched = m1.enrich_m1_result(
            self.result,
            resource_analysis=self.resource_analysis,
            supplement=self.supplement,
            samples=self.samples,
            relay_dropped=12,
        )
        markdown = m1.render_m1_markdown(
            enriched, self.resource_analysis, self.supplement
        )
        for heading in (
            "# SmartLink 屏幕 UDP M1 验收报告",
            "## 运行信息",
            "## 判定",
            "## 统计摘要",
            "## 资源趋势",
            "## 帧汇补充指标",
            "## 读表说明",
        ):
            self.assertIn(heading, markdown)
        self.assertIn("| 执行命令 |", markdown)
        self.assertIn("python automatic-test/m1_acceptance.py", markdown)
        self.assertIn("UdpRelay 双向 delay=100ms±20ms", markdown)
        self.assertIn("验收时长 | 600 秒", markdown)
        self.assertIn("丢帧率", markdown)
        self.assertIn("PeerDead 次数", markdown)
        self.assertIn("帧汇丢帧代理", markdown)
        self.assertLess(markdown.index("## 资源趋势"), markdown.index("## 读表说明"))

        with tempfile.TemporaryDirectory() as tmp:
            paths = m1.write_m1_reports(
                enriched, self.resource_analysis, self.supplement, Path(tmp) / "m1-out"
            )
            self.assertTrue(paths["md"].is_file())
            self.assertTrue(paths["json"].is_file())
            self.assertTrue(paths["csv"].is_file())
            payload = json.loads(paths["json"].read_text(encoding="utf-8"))
            self.assertEqual(payload["verdict"]["status"], "PASS")
            self.assertIn("resources", payload)
            self.assertIn("frame_sink_supplement", payload)
            with paths["csv"].open(encoding="utf-8", newline="") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual(len(rows), 8)

    def test_supplement_section_without_supplement(self) -> None:
        text = m1.render_supplement_section(None)
        self.assertIn("帧汇统计不足两条", text)


class TestM1Cli(unittest.TestCase):
    def test_default_duration_is_10_minutes(self) -> None:
        args = m1_cli.build_arg_parser().parse_args([])
        settings = m1_cli.settings_from_args(args)
        self.assertEqual(settings.duration_minutes, 10.0)
        self.assertEqual(settings.impair_loss, 0.03)

    def test_normalize_argv_supports_optional_run_and_rejects_parse(self) -> None:
        self.assertEqual(m1_cli.normalize_argv(["run", "--duration-minutes", "1"]), ["--duration-minutes", "1"])
        self.assertEqual(m1_cli.normalize_argv(["--duration-minutes", "1"]), ["--duration-minutes", "1"])
        with self.assertRaises(ValueError):
            m1_cli.normalize_argv(["parse", "--teamserver-log", "x"])

    def test_invalid_params_return_2(self) -> None:
        stderr = io.StringIO()
        with patch("sys.stderr", stderr):
            self.assertEqual(m1_cli.main(["--duration-minutes", "0"]), 2)
            self.assertEqual(m1_cli.main(["--impair-loss", "2"]), 2)
            self.assertEqual(m1_cli.main(["parse", "--teamserver-log", "x"]), 2)
        self.assertIn("--impair-loss", stderr.getvalue())

    def test_dry_run_prints_plan(self) -> None:
        out = io.StringIO()
        with redirect_stdout(out):
            code = m1_cli.main(["run", "--dry-run"])
        self.assertEqual(code, 0)
        text = out.getvalue()
        self.assertIn("duration_minutes = 10.0", text)
        self.assertIn("约 200ms RTT", text)
        self.assertIn("--scenario 41", text)

    @patch("m1_acceptance.subprocess.run")
    def test_main_delegates_to_test_py_scenario_41(self, mock_run: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=0)
        code = m1_cli.main(
            [
                "run",
                "--duration-minutes",
                "0.2",
                "--sample-interval-minutes",
                "0.05",
                "--out",
                "C:/tmp/m1-smoke",
            ]
        )
        self.assertEqual(code, 0)
        called_argv = mock_run.call_args.args[0]
        self.assertIn("41", called_argv)
        called_env = mock_run.call_args.kwargs["env"]
        self.assertEqual(called_env["SMARTLINK_M1_DURATION_MINUTES"], "0.2")
        self.assertEqual(called_env["SMARTLINK_M1_SAMPLE_INTERVAL_MINUTES"], "0.05")
        self.assertEqual(called_env["SMARTLINK_M1_IMPAIR_LOSS"], "0.03")
        self.assertEqual(called_env["SMARTLINK_M1_OUT"], "C:/tmp/m1-smoke")
        self.assertIn("m1_acceptance.py", called_env["SMARTLINK_M1_COMMAND"])


if __name__ == "__main__":
    unittest.main()
