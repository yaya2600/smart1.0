"""lib/soak_monitor.py 的纯逻辑单测：参数校验、PID 选择、采样解析与 CSV。"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.soak_monitor import (
    DEFAULT_DISCONNECT_MINUTES,
    DEFAULT_SAMPLE_INTERVAL_MINUTES,
    DEFAULT_SOAK_DURATION_MINUTES,
    CSV_COLUMNS,
    ProcessMetrics,
    SoakSample,
    SoakSettings,
    append_sample_csv,
    build_discover_processes_script,
    build_sample_script,
    collect_host_sample,
    count_log_occurrences,
    parse_process_list,
    parse_process_metrics,
    read_samples_csv,
    sample_process_metrics,
    sample_sqlite_bytes,
    select_target_pid,
    settings_from_env,
    settings_to_env,
    validate_soak_settings,
    write_samples_csv,
)


class TestSoakSettingsValidation(unittest.TestCase):
    def test_defaults_are_30_minutes_and_1_minute_sampling(self) -> None:
        settings = SoakSettings()
        self.assertEqual(settings.duration_minutes, 30.0)
        self.assertEqual(settings.sample_interval_minutes, 1.0)
        self.assertEqual(DEFAULT_SOAK_DURATION_MINUTES, 30.0)
        self.assertEqual(DEFAULT_SAMPLE_INTERVAL_MINUTES, 1.0)
        self.assertEqual(settings.disconnect_minutes, DEFAULT_DISCONNECT_MINUTES)
        validate_soak_settings(settings)

    def test_rejects_invalid_duration_and_interval(self) -> None:
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(duration_minutes=0))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(duration_minutes=float("nan")))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(sample_interval_minutes=0))
        validate_soak_settings(SoakSettings(duration_minutes=1, sample_interval_minutes=2))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(min_fps=-1))

    def test_rejects_unsafe_disconnect_and_view_hold(self) -> None:
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(disconnect_minutes=-1))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(disconnect_seconds=0))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(disconnect_seconds=26))
        # 断链关闭时 disconnect_seconds 不参与校验；视图关闭时长同理。
        validate_soak_settings(SoakSettings(disconnect_minutes=0, disconnect_seconds=999))
        validate_soak_settings(SoakSettings(view_toggle_minutes=0, view_closed_seconds=999))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(view_closed_seconds=30))
        with self.assertRaises(ValueError):
            validate_soak_settings(SoakSettings(view_toggle_minutes=-1))

    def test_env_roundtrip_and_invalid_number(self) -> None:
        settings = SoakSettings(
            duration_minutes=2.5,
            sample_interval_minutes=0.5,
            disconnect_minutes=1.0,
            disconnect_seconds=5.0,
            view_toggle_minutes=1.5,
            view_closed_seconds=4.0,
            min_fps=12.0,
            out_dir="C:/tmp/soak-out",
        )
        env = settings_to_env(settings)
        parsed = settings_from_env(env)
        self.assertEqual(parsed, settings)
        # 空串回退默认值。
        self.assertEqual(settings_from_env({}).duration_minutes, 30.0)
        with self.assertRaises(ValueError) as ctx:
            settings_from_env({"SMARTLINK_SOAK_DURATION_MINUTES": "abc"})
        self.assertIn("DURATION_MINUTES", str(ctx.exception))
        with self.assertRaises(ValueError):
            settings_from_env({"SMARTLINK_SOAK_DURATION_MINUTES": "-3"})


class TestProcessDiscoveryParsing(unittest.TestCase):
    def test_parse_single_object_and_array(self) -> None:
        single = '{"pid": 12, "start_time_utc": "2026-12-26T00:00:00Z"}'
        self.assertEqual(
            parse_process_list(single),
            [{"pid": 12, "start_time_utc": "2026-12-26T00:00:00Z"}],
        )
        array = '[{"pid": 1, "start_time_utc": "b"}, {"pid": 2, "start_time_utc": "a"}]'
        self.assertEqual(len(parse_process_list(array)), 2)
        self.assertEqual(parse_process_list(""), [])
        self.assertEqual(parse_process_list("not json"), [])
        self.assertEqual(parse_process_list('[{"pid": "bad"}]'), [])

    def test_select_target_pid_prefers_explicit_and_newest(self) -> None:
        procs = [
            {"pid": 10, "start_time_utc": "2026-12-26T00:00:01Z"},
            {"pid": 20, "start_time_utc": "2026-12-26T00:00:09Z"},
        ]
        self.assertEqual(select_target_pid(procs, preferred_pid=10), 10)
        self.assertEqual(select_target_pid(procs), 20)
        self.assertEqual(select_target_pid(procs, preferred_pid=99), None)
        self.assertEqual(select_target_pid(procs, preferred_pid=20, exclude_pids=[20]), None)
        self.assertEqual(select_target_pid([], preferred_pid=77), 77)
        self.assertEqual(select_target_pid([], preferred_pid=77, exclude_pids=[77]), None)
        self.assertEqual(select_target_pid([]), None)

    def test_scripts_contain_required_metrics(self) -> None:
        sample_script = build_sample_script(4321)
        for needle in (
            "Get-Process -Id 4321",
            "GetGuiResources",
            "WorkingSet64",
            "PrivateMemorySize64",
            "HandleCount",
            "ConvertTo-Json",
        ):
            self.assertIn(needle, sample_script)
        discover_script = build_discover_processes_script("SmartLink.exe")
        self.assertIn("$name='SmartLink'", discover_script)
        self.assertIn("StartTime", discover_script)


class TestProcessMetricsParsing(unittest.TestCase):
    def test_parse_valid_json_and_sentinels(self) -> None:
        text = (
            '{"pid":42,"rss_bytes":104857600,"private_bytes":52428800,'
            '"handles":321,"gdi_objects":17,"user_objects":-1,'
            '"cpu_seconds":1.5,"start_time_utc":"2026-12-26T00:00:00Z"}'
        )
        metrics = parse_process_metrics(text)
        self.assertIsInstance(metrics, ProcessMetrics)
        assert metrics is not None
        self.assertEqual(metrics.pid, 42)
        self.assertEqual(metrics.rss_bytes, 104857600)
        self.assertEqual(metrics.handles, 321)
        self.assertEqual(metrics.gdi_objects, 17)
        self.assertIsNone(metrics.user_objects)

    def test_parse_noisy_and_invalid(self) -> None:
        self.assertIsNone(parse_process_metrics(""))
        self.assertIsNone(parse_process_metrics("{broken"))
        self.assertIsNone(parse_process_metrics('{"pid": 0}'))
        noisy = 'WARNING noise\n{"pid":7,"rss_bytes":1024,"handles":-5}'
        metrics = parse_process_metrics(noisy)
        assert metrics is not None
        self.assertEqual(metrics.pid, 7)
        self.assertEqual(metrics.rss_bytes, 1024)
        self.assertIsNone(metrics.handles)

    @patch("lib.soak_monitor._is_windows", return_value=True)
    @patch("lib.soak_monitor.subprocess.run")
    def test_sample_process_metrics_runs_powershell_for_explicit_pid(self, mock_run, _win) -> None:
        mock_run.return_value.returncode = 0
        mock_run.return_value.stdout = '{"pid":9,"rss_bytes":2048,"handles":3,"gdi_objects":1,"user_objects":2}'
        metrics = sample_process_metrics(9)
        assert metrics is not None
        self.assertEqual(metrics.pid, 9)
        args = mock_run.call_args[0][0]
        self.assertIn("powershell", args[0].lower())
        self.assertIn("Get-Process -Id 9", args[-1])

    @patch("lib.soak_monitor._is_windows", return_value=True)
    @patch("lib.soak_monitor.subprocess.run")
    def test_sample_process_metrics_tolerates_timeout(self, mock_run, _win) -> None:
        import subprocess

        mock_run.side_effect = subprocess.TimeoutExpired("powershell", 1)
        self.assertIsNone(sample_process_metrics(9))


class TestSqliteSampling(unittest.TestCase):
    def test_sums_main_wal_shm(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "smartlink.sqlite"
            Path(str(db) + "-wal").write_bytes(b"x" * 100)
            Path(str(db) + "-shm").write_bytes(b"x" * 20)
            db.write_bytes(b"x" * 1000)
            total, wal = sample_sqlite_bytes(db)
            self.assertEqual(total, 1120)
            self.assertEqual(wal, 100)

    def test_missing_database(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(sample_sqlite_bytes(Path(tmp) / "missing.sqlite"), (None, None))


class TestSampleCsv(unittest.TestCase):
    def _sample(self, index: int, rss: float | None = 100.5) -> SoakSample:
        return SoakSample(
            sample_index=index,
            elapsed_seconds=60.0 * index,
            wall_time="2026-12-26T00:00:00+0800",
            phase="steady",
            pid=123,
            rss_mb=rss,
            handles=300,
            gdi_objects=10,
            user_objects=None,
            sqlite_bytes=4096,
            sqlite_wal_bytes=512,
            fps=29.97,
            stored=100 + index,
            peer_dead=0,
            note="ok",
        )

    def test_csv_roundtrip_and_live_append(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "soak.csv"
            samples = [self._sample(1), self._sample(2, rss=None)]
            write_samples_csv(path, samples)
            loaded = read_samples_csv(path)
            self.assertEqual(len(loaded), 2)
            self.assertAlmostEqual(loaded[0].rss_mb or 0.0, 100.5, places=3)
            self.assertIsNone(loaded[1].rss_mb)
            self.assertIsNone(loaded[1].user_objects)
            self.assertEqual(loaded[0].handles, 300)

            live = Path(tmp) / "live.csv"
            append_sample_csv(live, self._sample(1))
            append_sample_csv(live, self._sample(2))
            lines = live.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), 3)
            self.assertEqual(lines[0].split(","), list(CSV_COLUMNS))
            self.assertEqual(len(read_samples_csv(live)), 2)

    def test_collect_host_sample_fills_and_notes_failure(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "db.sqlite"
            db.write_bytes(b"x" * 2048)
            with patch(
                "lib.soak_monitor.sample_process_metrics",
                return_value=ProcessMetrics(
                    pid=55,
                    rss_bytes=2 * 1024 * 1024,
                    private_bytes=1024 * 1024,
                    handles=12,
                    gdi_objects=3,
                    user_objects=4,
                ),
            ):
                sample = collect_host_sample(
                    sample_index=1, elapsed_seconds=1.5, pid=55, db_path=db
                )
            self.assertEqual(sample.pid, 55)
            self.assertEqual(sample.rss_mb, 2.0)
            self.assertEqual(sample.private_mb, 1.0)
            self.assertEqual(sample.handles, 12)
            self.assertEqual(sample.gdi_objects, 3)
            self.assertEqual(sample.user_objects, 4)
            self.assertEqual(sample.sqlite_bytes, 2048)
            with patch("lib.soak_monitor.sample_process_metrics", return_value=None):
                failed = collect_host_sample(
                    sample_index=2, elapsed_seconds=2.0, pid=55, db_path=db, note="phase"
                )
            self.assertIsNone(failed.rss_mb)
            self.assertIn("进程采样失败", failed.note)
            self.assertIn("phase", failed.note)


class TestLogOccurrenceCount(unittest.TestCase):
    def test_counts_lines_across_logs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            (directory / "master-x01.log").write_text(
                'ok line\nscreen udp peer considered dead; channel reset\n', encoding="utf-8"
            )
            (directory / "master-x02.log").write_text(
                'again peer considered dead\n', encoding="utf-8"
            )
            self.assertEqual(
                count_log_occurrences(directory, "master-x", 0.0, "peer considered dead"),
                2,
            )
            self.assertEqual(
                count_log_occurrences(directory, "master-x", 0.0, "not-there"), 0
            )

    @unittest.skipUnless(sys.platform == "win32", "PowerShell 采样只在 Windows 验证")
    def test_live_sample_current_process(self) -> None:
        metrics = sample_process_metrics(os.getpid())
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertEqual(metrics.pid, os.getpid())
        self.assertIsNotNone(metrics.rss_bytes)
        self.assertGreater(metrics.rss_bytes or 0, 0)
        self.assertIsNotNone(metrics.handles)
        self.assertGreater(metrics.handles or 0, 0)
        self.assertIsNotNone(metrics.gdi_objects)
        self.assertIsNotNone(metrics.user_objects)


if __name__ == "__main__":
    unittest.main()
