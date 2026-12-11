"""
tests/test_app_resource_monitor.py — Unit tests for lib/app_resource_monitor.py.

监控口径已从 teamserver 改为单 exe（SmartLink.exe）：这里覆盖配置读取
（``[app]`` 优先、``[teamserver]`` 兼容）、PID 解析、CPU / RSS 采样命令，
以及三种采样模式的选择。
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.app_resource_monitor import (
    AppMonitorSettings,
    AppResourceMonitor,
    AppSshConfig,
    ResourceSample,
    assert_resource_limits,
    find_local_app_pid,
    format_samples_for_output,
    is_loopback_host,
    load_app_monitor_settings,
    parse_ps_cpu_rss_line,
    parse_tasklist_pid,
    resolve_app_host,
    sample_local_app_cpu_rss,
    sample_remote_app_cpu_rss,
)


class TestResolveAppHost(unittest.TestCase):
    """``[app]`` → ``[teamserver]`` → ``[server].url`` → ``127.0.0.1``。"""

    def test_app_section_wins(self) -> None:
        env = {"app": {"host": "10.0.0.5"}, "server": {"url": "wss://127.0.0.1:1"}}
        self.assertEqual(resolve_app_host(env), "10.0.0.5")

    def test_teamserver_fallback(self) -> None:
        env = {"teamserver": {"host": "10.0.0.6"}, "server": {"url": "wss://x:1"}}
        self.assertEqual(resolve_app_host(env), "10.0.0.6")

    def test_app_beats_teamserver(self) -> None:
        env = {"app": {"host": "app-host"}, "teamserver": {"host": "ts-host"}}
        self.assertEqual(resolve_app_host(env), "app-host")

    def test_from_server_url(self) -> None:
        env = {"server": {"url": "https://agent.example.com:40156"}}
        self.assertEqual(resolve_app_host(env), "agent.example.com")

    def test_default_when_nothing_set(self) -> None:
        self.assertEqual(resolve_app_host({"server": {"url": ""}}), "127.0.0.1")


class TestIsLoopback(unittest.TestCase):
    def test_common_loopbacks(self) -> None:
        self.assertTrue(is_loopback_host("127.0.0.1"))
        self.assertTrue(is_loopback_host("localhost"))
        self.assertTrue(is_loopback_host("::1"))
        self.assertTrue(is_loopback_host(""))

    def test_non_loopback(self) -> None:
        self.assertFalse(is_loopback_host("192.168.1.10"))
        self.assertFalse(is_loopback_host("agent.example.com"))


class TestParsePsLine(unittest.TestCase):
    def test_basic(self) -> None:
        cpu, rss = parse_ps_cpu_rss_line("  12.5  204800 \n")
        self.assertEqual(cpu, 12.5)
        self.assertEqual(rss, 204800)

    def test_takes_first_line_only(self) -> None:
        cpu, rss = parse_ps_cpu_rss_line("3.5 4096\n9.9 999")
        self.assertEqual((cpu, rss), (3.5, 4096))

    def test_empty_and_garbage(self) -> None:
        self.assertEqual(parse_ps_cpu_rss_line(""), (None, None))
        self.assertEqual(parse_ps_cpu_rss_line("%CPU RSS"), (None, None))


class TestParseTasklistPid(unittest.TestCase):
    def test_csv_row(self) -> None:
        out = '"SmartLink.exe","4321","Console","1","123,456 K"\n'
        self.assertEqual(parse_tasklist_pid(out, "SmartLink.exe"), 4321)

    def test_case_insensitive_image_name(self) -> None:
        out = '"smartlink.EXE","77","Console","1","1 K"\n'
        self.assertEqual(parse_tasklist_pid(out, "SmartLink.exe"), 77)

    def test_skips_localized_no_task_line(self) -> None:
        out = "INFO: No tasks are running which match the specified criteria.\n"
        self.assertIsNone(parse_tasklist_pid(out, "SmartLink.exe"))

    def test_first_match_wins(self) -> None:
        out = '"smartlink.exe","11","Console","1","1 K"\n"smartlink.exe","22","Console","1","1 K"\n'
        self.assertEqual(parse_tasklist_pid(out, "SmartLink.exe"), 11)

    def test_malformed_pid(self) -> None:
        out = '"smartlink.exe","nope","Console","1","1 K"\n'
        self.assertIsNone(parse_tasklist_pid(out, "SmartLink.exe"))


class TestLoadSettings(unittest.TestCase):
    def test_defaults(self) -> None:
        env = {"server": {"url": "https://127.0.0.1:1"}}
        s = load_app_monitor_settings(env)
        self.assertIsInstance(s, AppMonitorSettings)
        self.assertEqual(s.host, "127.0.0.1")
        self.assertEqual(s.cpu_limit_pct, 80.0)
        self.assertIsNone(s.rss_limit_mb)
        self.assertEqual(s.image_name, "SmartLink.exe")
        self.assertIsNone(s.ssh)

    def test_ssh_requires_user_and_key(self) -> None:
        env = {
            "app": {
                "host": "10.0.0.2",
                "ssh_user": "ops",
                "ssh_key": "/home/ops/.ssh/id_ed25519",
                "ssh_port": 2222,
                "rss_limit_mb": 4096,
            }
        }
        s = load_app_monitor_settings(env)
        self.assertEqual(s.host, "10.0.0.2")
        self.assertEqual(s.rss_limit_mb, 4096.0)
        assert s.ssh is not None
        self.assertEqual(s.ssh.user, "ops")
        self.assertEqual(s.ssh.key, "/home/ops/.ssh/id_ed25519")
        self.assertEqual(s.ssh.port, 2222)
        self.assertEqual(s.ssh.host, "10.0.0.2")

    def test_ssh_missing_key_disables_remote(self) -> None:
        s = load_app_monitor_settings({"app": {"host": "10.0.0.3", "ssh_user": "ops"}})
        self.assertIsNone(s.ssh)

    def test_image_name_override(self) -> None:
        s = load_app_monitor_settings({"app": {"image_name": "SmartLink-v2.exe"}})
        self.assertEqual(s.image_name, "SmartLink-v2.exe")

    def test_default_cpu_limit_override(self) -> None:
        s = load_app_monitor_settings({}, default_cpu_limit_pct=55.0)
        self.assertEqual(s.cpu_limit_pct, 55.0)

    def test_teamserver_compat_keys(self) -> None:
        env = {"teamserver": {"host": "10.0.0.7", "cpu_limit_pct": 60}}
        s = load_app_monitor_settings(env)
        self.assertEqual(s.host, "10.0.0.7")
        self.assertEqual(s.cpu_limit_pct, 60.0)


class TestFindLocalPid(unittest.TestCase):
    @patch("lib.app_resource_monitor._is_windows", return_value=True)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_windows_tasklist(self, mock_run: MagicMock, _win: MagicMock) -> None:
        mock_run.return_value = MagicMock(
            returncode=0, stdout='"smartlink.exe","4321","Console","1","1 K"\n'
        )
        self.assertEqual(find_local_app_pid(), 4321)
        args = mock_run.call_args[0][0]
        self.assertEqual(args[0], "tasklist")
        self.assertIn("IMAGENAME eq SmartLink.exe", args)

    @patch("lib.app_resource_monitor._is_windows", return_value=False)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_posix_pgrep(self, mock_run: MagicMock, _win: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=0, stdout="777\n")
        self.assertEqual(find_local_app_pid(), 777)
        self.assertEqual(mock_run.call_args[0][0], ["pgrep", "-x", "SmartLink"])

    @patch("lib.app_resource_monitor._is_windows", return_value=False)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_posix_ps_fallback(self, mock_run: MagicMock, _win: MagicMock) -> None:
        mock_run.side_effect = [
            MagicMock(returncode=1, stdout=""),
            MagicMock(returncode=0, stdout="  555 SmartLink.exe  1.2\n"),
        ]
        self.assertEqual(find_local_app_pid(), 555)

    @patch("lib.app_resource_monitor._is_windows", return_value=True)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_windows_missing_process(self, mock_run: MagicMock, _win: MagicMock) -> None:
        mock_run.return_value = MagicMock(
            returncode=0,
            stdout="INFO: No tasks are running which match the specified criteria.\n",
        )
        self.assertIsNone(find_local_app_pid())


class TestSampleLocal(unittest.TestCase):
    @patch("lib.app_resource_monitor._is_windows", return_value=True)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_windows_uses_pid_and_powershell(
        self, mock_run: MagicMock, _win: MagicMock
    ) -> None:
        mock_run.return_value = MagicMock(returncode=0, stdout="12.5 204800\n")
        self.assertEqual(sample_local_app_cpu_rss(4321), (12.5, 204800))
        args = mock_run.call_args[0][0]
        self.assertEqual(args[0], "powershell")
        self.assertIn("-Id 4321", args[-1])

    @patch("lib.app_resource_monitor._is_windows", return_value=False)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_posix_uses_ps(self, mock_run: MagicMock, _win: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=0, stdout="4.0 8192\n")
        self.assertEqual(sample_local_app_cpu_rss(99), (4.0, 8192))
        self.assertEqual(
            mock_run.call_args[0][0], ["ps", "-p", "99", "-o", "%cpu=,rss="]
        )

    @patch("lib.app_resource_monitor._is_windows", return_value=True)
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_failure_returns_empty(self, mock_run: MagicMock, _win: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=1, stdout="")
        self.assertEqual(sample_local_app_cpu_rss(1), (None, None))


class TestSampleRemote(unittest.TestCase):
    @patch("lib.app_resource_monitor.subprocess.run")
    def test_parses_ssh_output(self, mock_run: MagicMock) -> None:
        mock_run.return_value = MagicMock(returncode=0, stdout="3.25 2048\n")
        cfg = AppSshConfig(host="203.0.113.9", user="ops", port=2222, key="/k")
        self.assertEqual(sample_remote_app_cpu_rss(cfg), (3.25, 2048))
        args = mock_run.call_args[0][0]
        self.assertEqual(args[0], "ssh")
        self.assertIn("ops@203.0.113.9", args)


class TestConfigure(unittest.TestCase):
    def test_local(self) -> None:
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=80.0, rss_limit_mb=None)
        m = AppResourceMonitor(s)
        m.configure()
        self.assertEqual(m.mode, "local")
        self.assertIsNone(m.disable_reason)

    def test_remote_with_ssh(self) -> None:
        ssh = AppSshConfig(host="10.0.0.8", user="ops", port=22, key="/k")
        s = AppMonitorSettings(
            host="10.0.0.8", cpu_limit_pct=80.0, rss_limit_mb=None, ssh=ssh
        )
        m = AppResourceMonitor(s)
        m.configure()
        self.assertEqual(m.mode, "remote")

    def test_remote_without_ssh_disables(self) -> None:
        s = AppMonitorSettings(host="203.0.113.1", cpu_limit_pct=80.0, rss_limit_mb=None)
        m = AppResourceMonitor(s)
        m.configure()
        self.assertEqual(m.mode, "disabled")
        assert m.disable_reason is not None
        self.assertIn("ssh_user", m.disable_reason)

    @patch("lib.app_resource_monitor.sample_local_app_cpu_rss")
    def test_take_edge_sample_updates_peak(self, mock_sample: MagicMock) -> None:
        mock_sample.side_effect = [(15.0, 1000), (5.0, 2000)]
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=80.0, rss_limit_mb=None)
        m = AppResourceMonitor(s, pid=42)
        m.configure()
        edge = m.take_edge_sample("checkin_start")
        assert edge is not None
        self.assertEqual(edge.phase, "checkin_start")
        self.assertEqual(edge.cpu_pct, 15.0)
        m.take_edge_sample("checkin_end")
        self.assertEqual(m.max_cpu, 15.0)
        self.assertEqual(m.max_rss_kb, 2000)
        # 传了 PID 就必须直接按 PID 采样，避免落到上一轮残留实例上。
        self.assertEqual(mock_sample.call_args[0][0], 42)

    @patch("lib.app_resource_monitor.sample_local_app_cpu_rss")
    def test_failed_sample_is_not_recorded(self, mock_sample: MagicMock) -> None:
        mock_sample.return_value = (None, None)
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=80.0, rss_limit_mb=None)
        m = AppResourceMonitor(s)
        m.configure()
        self.assertIsNone(m.take_edge_sample("checkin_start"))
        self.assertEqual(m.samples, [])


class TestAssertResourceLimits(unittest.TestCase):
    def test_cpu_exceeds(self) -> None:
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=50.0, rss_limit_mb=None)
        errs = assert_resource_limits(s, max_cpu=90.0, max_rss_kb=100, had_samples=True)
        self.assertEqual(len(errs), 1)
        self.assertIn("CPU peaked", errs[0])

    def test_rss_exceeds(self) -> None:
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=100.0, rss_limit_mb=1.0)
        errs = assert_resource_limits(
            s, max_cpu=1.0, max_rss_kb=3 * 1024, had_samples=True
        )
        self.assertEqual(len(errs), 1)
        self.assertIn("RSS peaked", errs[0])

    def test_skips_when_no_samples(self) -> None:
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=1.0, rss_limit_mb=1.0)
        self.assertEqual(
            assert_resource_limits(s, max_cpu=99.0, max_rss_kb=0, had_samples=False), []
        )

    def test_within_limits(self) -> None:
        s = AppMonitorSettings(host="127.0.0.1", cpu_limit_pct=80.0, rss_limit_mb=8192.0)
        self.assertEqual(
            assert_resource_limits(s, max_cpu=12.0, max_rss_kb=204800, had_samples=True),
            [],
        )


class TestFormatSamples(unittest.TestCase):
    def test_formats(self) -> None:
        samples = [
            ResourceSample(1.0, 10.0, 1024, "checkin_start"),
            ResourceSample(2.0, 20.0, 2048, ""),
        ]
        out = format_samples_for_output(samples)
        self.assertIn("checkin_start", out)
        self.assertIn("rss_mb=1.0", out)
        self.assertIn("rss_mb=2.0", out)

    def test_empty(self) -> None:
        self.assertEqual(format_samples_for_output([]), "(none)")


if __name__ == "__main__":
    unittest.main()