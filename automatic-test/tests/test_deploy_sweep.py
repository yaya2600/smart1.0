"""sweep_leftover_agent_processes 的单元测试。

为什么单独成文件：该函数是场景 11 失败的修复项（遗留 Phantom 进程每 2 秒
重试，打满 teamserver 的 ECDH 注册限流）。测试覆盖三条分支：Linux 按
/proc/<pid>/exe 前缀匹配、Windows 按进程名匹配、远程调用异常时静默返回 0。
"""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib import deploy
from lib.deploy import TargetConfig, sweep_leftover_agent_processes

_KEY_PATH: str | None = None


def _key_path() -> str:
    """单元测试需要一个真实存在的密钥文件路径。"""

    global _KEY_PATH
    if _KEY_PATH is None:
        fd, path = tempfile.mkstemp(prefix="sweep-test-key-")
        os.close(fd)
        _KEY_PATH = path
    return _KEY_PATH


def _make_target(**kwargs) -> TargetConfig:
    defaults = dict(
        host="10.10.10.7",
        port=22,
        user="kali",
        work_dir="/tmp/rc-test",
        key=_key_path(),
    )
    defaults.update(kwargs)
    return TargetConfig(**defaults)


class TestSweepLeftoverAgentProcesses(unittest.TestCase):
    def setUp(self) -> None:
        # 全局不可达集合是模块级状态，测试间必须隔离。
        deploy.clear_globally_unreachable_hosts()

    @patch("lib.deploy.run_remote", return_value="SWEPT:2\n")
    def test_linux_returns_killed_count(self, mock_remote: object) -> None:
        target = _make_target(platform="linux")
        slept = sweep_leftover_agent_processes(target)
        self.assertEqual(slept, 2)
        script = mock_remote.call_args.args[1]
        # 必须按 work_dir 前缀匹配 exe，且用 SIGKILL（SIGTERM 会被 Phantom 忽略）。
        self.assertIn("/tmp/rc-test/", script)
        self.assertIn("kill -9", script)

    @patch("lib.deploy.run_remote", return_value="noise\nSWEPT:0\n")
    def test_linux_zero_when_clean(self, mock_remote: object) -> None:
        self.assertEqual(sweep_leftover_agent_processes(_make_target()), 0)

    @patch("lib.deploy.run_remote", side_effect=RuntimeError("ssh down"))
    def test_linux_failure_is_non_fatal(self, mock_remote: object) -> None:
        # 清理是尽力而为：SSH 失败不能抛，否则整个测试轮次中断。
        self.assertEqual(sweep_leftover_agent_processes(_make_target()), 0)

    @patch("lib.deploy._run_ssh_cli_with_retry")
    def test_windows_returns_killed_count(self, mock_ssh: object) -> None:
        mock_ssh.return_value = subprocess.CompletedProcess(
            args=[], returncode=0, stdout="SWEPT:3\r\n", stderr=""
        )
        target = _make_target(
            host="10.10.10.9",
            user="Administrator",
            work_dir=r"C:\Temp\rc-test",
            platform="windows",
        )
        self.assertEqual(sweep_leftover_agent_processes(target), 3)
        remote = mock_ssh.call_args.args[0][-1]
        # 文件删除后 Process.Path 为空，只能按进程名匹配。
        self.assertIn("-EncodedCommand", remote)

    @patch("lib.deploy._run_ssh_cli_with_retry", side_effect=OSError("ssh down"))
    def test_windows_failure_is_non_fatal(self, mock_ssh: object) -> None:
        target = _make_target(platform="windows", work_dir=r"C:\Temp\rc-test")
        self.assertEqual(sweep_leftover_agent_processes(target), 0)

    @patch("lib.deploy.run_remote")
    def test_unreachable_host_skips_remote(self, mock_remote: object) -> None:
        target = _make_target()
        deploy.mark_host_unreachable(target.host)
        self.assertEqual(sweep_leftover_agent_processes(target), 0)
        mock_remote.assert_not_called()


if __name__ == "__main__":
    unittest.main()
