"""lib/soak_report.py 的纯逻辑单测：单调检测、阈值判定、Markdown/CSV 报告。"""

from __future__ import annotations

import csv
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.soak_monitor import SoakSample, read_samples_csv
from lib.soak_report import (
    SoakThresholds,
    analyze_samples,
    analyze_soak,
    is_monotonically_rising,
    linear_slope_per_minute,
    render_metrics_table,
    render_soak_markdown,
    write_soak_reports,
)


def _make_samples(count: int = 8, **overrides) -> list[SoakSample]:
    """生成稳定基线采样；overrides 可传字段名 -> 值列表或单值。"""
    samples: list[SoakSample] = []
    for i in range(count):
        values = {
            "rss_mb": 200.0 + (i % 2) * 1.0,
            "private_mb": 180.0,
            "handles": 400 + (i % 2) * 3,
            "gdi_objects": 20 + (i % 2),
            "user_objects": 30 + (i % 2),
            "sqlite_bytes": (4 * 1024 * 1024) + (i % 2) * 1024,
            "fps": 29.5,
            "stored": 100 + i * 150,
            "malformed": 0,
            "peer_dead": 0,
            "note": "",
        }
        for key, spec in overrides.items():
            values[key] = spec[i] if isinstance(spec, list) else spec
        samples.append(
            SoakSample(
                sample_index=i + 1,
                elapsed_seconds=i * 60.0,
                wall_time=f"2026-12-26T00:{i:02d}:00+0800",
                pid=1234,
                **values,
            )
        )
    return samples


class TestTrendMath(unittest.TestCase):
    def test_linear_slope_per_minute(self) -> None:
        # 每 60 秒上涨 2 -> 2 每分钟。
        slope = linear_slope_per_minute([0, 60, 120, 180], [10, 12, 14, 16])
        self.assertAlmostEqual(slope, 2.0, places=6)
        self.assertEqual(linear_slope_per_minute([0], [1]), 0.0)
        self.assertEqual(linear_slope_per_minute([1, 1], [1, 2]), 0.0)

    def test_monotonic_rising_detects_leak(self) -> None:
        values = [100, 101, 103, 104, 106, 108]
        self.assertTrue(
            is_monotonically_rising(values, noise=1.0, min_growth=5.0, min_samples=6)
        )

    def test_monotonic_rising_tolerates_small_noise_but_not_drop(self) -> None:
        noisy = [100, 101, 100.5, 103, 104, 107]
        self.assertTrue(
            is_monotonically_rising(noisy, noise=1.0, min_growth=5.0, min_samples=6)
        )
        dropped = [100, 101, 95, 104, 106, 108]
        self.assertFalse(
            is_monotonically_rising(dropped, noise=1.0, min_growth=5.0, min_samples=6)
        )

    def test_monotonic_rising_requires_growth_and_samples(self) -> None:
        flat = [100, 101, 102, 102, 102, 102]
        self.assertFalse(
            is_monotonically_rising(flat, noise=1.0, min_growth=5.0, min_samples=6)
        )
        short = [100, 102, 104]
        self.assertFalse(
            is_monotonically_rising(short, noise=1.0, min_growth=1.0, min_samples=6)
        )
        decreasing = [108, 106, 104, 102, 100, 98]
        self.assertFalse(
            is_monotonically_rising(decreasing, noise=1.0, min_growth=1.0, min_samples=6)
        )


class TestAnalyzeSamples(unittest.TestCase):
    def test_stable_run_passes(self) -> None:
        analysis = analyze_samples(_make_samples(), require_windows_metrics=True)
        self.assertEqual(analysis["verdict"]["status"], "PASS")
        self.assertEqual(analysis["verdict"]["reasons"], [])
        metrics = analysis["metrics"]
        self.assertEqual(metrics["rss_mb"]["valid_count"], 8)
        self.assertFalse(metrics["rss_mb"]["monotonic"])
        self.assertAlmostEqual(analysis["fps"]["avg"], 29.5, places=2)
        self.assertEqual(analysis["peer_dead_total"], 0)

    def test_threshold_failure_with_zigzag(self) -> None:
        # RSS 净增 80 MiB > 64 阈值，但中途回落，不触发单调上涨。
        rss = [200, 260, 220, 280, 230, 290, 250, 280]
        analysis = analyze_samples(_make_samples(rss_mb=rss), require_windows_metrics=True)
        self.assertEqual(analysis["verdict"]["status"], "FAIL")
        joined = " ".join(analysis["verdict"]["reasons"])
        self.assertIn("RSS 内存净增长", joined)
        self.assertNotIn("单调上涨", joined)

    def test_monotonic_growth_fails_below_hard_limit(self) -> None:
        rss = [200, 202, 204, 206, 208, 210, 212, 214]
        analysis = analyze_samples(_make_samples(rss_mb=rss), require_windows_metrics=True)
        self.assertEqual(analysis["verdict"]["status"], "FAIL")
        self.assertTrue(analysis["metrics"]["rss_mb"]["monotonic"])
        joined = " ".join(analysis["verdict"]["reasons"])
        self.assertIn("RSS 内存单调上涨", joined)
        self.assertNotIn("超过阈值", joined)

    def test_handle_gdi_user_and_sqlite_monotonic_detection(self) -> None:
        handles = [300, 305, 310, 315, 320, 325, 330, 335]
        gdi = [10, 12, 14, 16, 18, 20, 22, 24]
        user = [20, 22, 24, 26, 28, 30, 32, 34]
        sqlite_mb = [10, 11, 12, 13, 14, 15, 16, 17]
        analysis = analyze_samples(
            _make_samples(
                handles=handles,
                gdi_objects=gdi,
                user_objects=user,
                sqlite_bytes=[int(v * 1024 * 1024) for v in sqlite_mb],
            ),
            require_windows_metrics=True,
        )
        metrics = analysis["metrics"]
        self.assertTrue(metrics["handles"]["monotonic"])
        self.assertTrue(metrics["gdi_objects"]["monotonic"])
        self.assertTrue(metrics["user_objects"]["monotonic"])
        self.assertTrue(metrics["sqlite_mb"]["monotonic"])
        joined = " ".join(analysis["verdict"]["reasons"])
        for label in ("句柄数", "GDI 对象", "USER 对象", "SQLite 体积"):
            self.assertIn(label, joined)

    def test_fps_and_peer_dead_failures(self) -> None:
        analysis = analyze_samples(
            _make_samples(fps=3.0, peer_dead=[0, 0, 0, 0, 1, 1, 1, 1]),
            require_windows_metrics=True,
        )
        joined = " ".join(analysis["verdict"]["reasons"])
        self.assertIn("平均帧率", joined)
        self.assertIn("PeerDead 1 次", joined)
        self.assertEqual(analysis["verdict"]["status"], "FAIL")

    def test_missing_fps_and_windows_metrics(self) -> None:
        samples = _make_samples(handles=None, gdi_objects=None, user_objects=None, fps=None)
        on_windows = analyze_samples(samples, require_windows_metrics=True)
        joined = " ".join(on_windows["verdict"]["reasons"])
        for label in ("句柄数", "GDI 对象", "USER 对象", "帧率"):
            self.assertIn(label, joined)
        on_other = analyze_samples(samples, require_windows_metrics=False)
        other_joined = " ".join(on_other["verdict"]["reasons"])
        self.assertNotIn("句柄数", other_joined)
        self.assertIn("帧率", other_joined)
        self.assertTrue(
            any("句柄数" in warning for warning in on_other["verdict"]["warnings"])
        )

    def test_partial_missing_sqlite_warns_not_fails(self) -> None:
        sqlite = [4 * 1024 * 1024] * 7 + [None]
        analysis = analyze_samples(
            _make_samples(sqlite_bytes=sqlite), require_windows_metrics=True
        )
        self.assertEqual(analysis["verdict"]["status"], "PASS")
        self.assertTrue(
            any("SQLite 体积 缺失 1/8" in w for w in analysis["verdict"]["warnings"])
        )

    def test_empty_samples_fails(self) -> None:
        analysis = analyze_samples([], require_windows_metrics=True)
        self.assertEqual(analysis["verdict"]["status"], "FAIL")
        self.assertIn("没有采样数据", analysis["verdict"]["reasons"][0])


class TestSoakReport(unittest.TestCase):
    def _report(self) -> dict:
        events = [
            {
                "elapsed_seconds": 300.0,
                "wall_time": "2026-12-26T00:05:00+0800",
                "action": "disconnect",
                "status": "ok",
                "detail": "pause relay",
            }
        ]
        return analyze_soak(
            _make_samples(),
            meta={
                "generated_at": "2026-12-26T00:00:00+0800",
                "command": "python automatic-test/soak_test.py --duration-minutes 30",
                "duration_minutes": 30.0,
                "actual_duration_seconds": 1800.0,
                "sample_interval_minutes": 1.0,
                "pid": 4321,
                "image_name": "SmartLink.exe",
                "platform": "Windows",
                "disconnect_minutes": 5.0,
                "disconnect_seconds": 10.0,
                "view_toggle_minutes": 5.0,
                "view_closed_seconds": 8.0,
                "min_fps": 5.0,
                "out_dir": "automatic-test/runs/soak-test",
            },
            events=events,
            thresholds=SoakThresholds(),
            require_windows_metrics=True,
        )

    def test_event_error_fails_verdict(self) -> None:
        report = self._report()
        self.assertEqual(report["verdict"]["status"], "PASS")
        report = analyze_soak(
            _make_samples(),
            meta={"out_dir": "x"},
            events=[{"action": "view_open", "status": "error", "detail": "no row"}],
            require_windows_metrics=True,
        )
        self.assertEqual(report["verdict"]["status"], "FAIL")
        self.assertIn("view_open 失败: no row", report["verdict"]["reasons"])

    def test_markdown_contains_sections_and_thresholds(self) -> None:
        markdown = render_soak_markdown(self._report())
        for heading in (
            "# SmartLink 屏幕长跑衰老压测报告",
            "## 运行信息",
            "## 判定",
            "## 资源趋势摘要",
            "## 帧率摘要",
            "## 周期动作",
            "## 采样明细",
            "## 读表说明",
        ):
            self.assertIn(heading, markdown)
        self.assertIn("python automatic-test/soak_test.py", markdown)
        self.assertIn("**PASS**", markdown)
        self.assertIn("pause relay", markdown)
        self.assertIn("≤64MB", markdown)

    def test_metrics_table_escapes_and_formats(self) -> None:
        report = self._report()
        lines = render_metrics_table(report["metrics"])
        self.assertTrue(any("RSS 内存" in line and "MB" in line for line in lines))
        self.assertTrue(any("句柄数" in line for line in lines))

    def test_write_soak_reports_creates_csv_md_json(self) -> None:
        report = self._report()
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "soak-out"
            paths = write_soak_reports(report, out)
            self.assertTrue(paths["md"].is_file())
            self.assertTrue(paths["json"].is_file())
            self.assertTrue(paths["csv"].is_file())
            loaded = json.loads(paths["json"].read_text(encoding="utf-8"))
            self.assertEqual(loaded["verdict"]["status"], "PASS")
            self.assertEqual(len(read_samples_csv(paths["csv"])), 8)
            with paths["csv"].open(encoding="utf-8", newline="") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual(len(rows), 8)
            self.assertEqual(rows[0]["sample_index"], "1")
            self.assertIn("长跑衰老压测报告", paths["md"].read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
