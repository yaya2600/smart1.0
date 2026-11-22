"""
tests/test_phantom_remote.py — 远端 Phantom 启动命令的构造约束。

只验证字符串形状，不连靶机；真正的启动由场景 32/33/34 覆盖。
回归点：mkdir 必须出现在重定向之前，否则目录不存在时后台子 shell
立刻退出，$! 变成死 PID，场景误报「Phantom 提前退出」。
"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.phantom_remote import PID_MARKER, build_phantom_start_command


class BuildPhantomStartCommandTest(unittest.TestCase):
    def test_mkdir_runs_before_redirect_is_opened(self):
        command = build_phantom_start_command("http://10.0.0.1:18080/")
        self.assertLess(command.index("mkdir -p"), command.index(">"))

    def test_old_subshell_mkdir_shape_is_gone(self):
        command = build_phantom_start_command("http://10.0.0.1:18080/")
        self.assertNotIn("( mkdir", command)

    def test_keeps_setsid_exec_and_pid_marker(self):
        command = build_phantom_start_command("http://10.0.0.1:18080/")
        self.assertIn("exec setsid", command)
        self.assertIn("< /dev/null", command)
        self.assertTrue(command.endswith(f"echo {PID_MARKER}$!"))

    def test_custom_paths_and_sleep_values(self):
        command = build_phantom_start_command(
            "http://10.0.0.2:9000",
            binary="/opt/p/phantom",
            remote_dir="/var/tmp/x",
            remote_log="/var/tmp/x/out.log",
            sleep_delay_ms=2500,
            sleep_jitter=15,
        )
        self.assertIn("mkdir -p /var/tmp/x;", command)
        self.assertIn("> /var/tmp/x/out.log", command)
        self.assertIn("--sleep-delay-ms 2500 --sleep-jitter 15", command)


if __name__ == "__main__":
    unittest.main()
