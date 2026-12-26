"""
lib/agent_checkin.py 的单元测试。

只覆盖纯逻辑：可执行文件优先级、命令行拼装、SQLite 辅助计数、ESTABLISHED
轮询的命中 / 超时分支、日志尾部截断。不拉起真实进程，也不依赖正在运行的
SmartLink 或 Specter。
"""

from __future__ import annotations

import contextlib
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.agent_checkin import (
    SPECTER_EXE_CANDIDATES,
    build_callback_url,
    build_specter_command,
    count_agents_in_sqlite,
    resolve_specter_exe,
    tail_text,
    wait_for_agent_row,
    wait_for_established,
)
from lib.app_boot import inject_listener_legacy_mode, parse_profile_listener_port
from lib.wait import ScenarioFailed


def _touch(path: Path) -> None:
    """建一个空文件（连同父目录），模拟构建产物存在。"""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"")


class ResolveSpecterExeTests(unittest.TestCase):
    """候选优先级：固定顺序，不看文件修改时间。"""

    def test_prefers_msvc_release_even_if_debug_is_newer(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for parts in SPECTER_EXE_CANDIDATES:
                _touch(root.joinpath(*parts))
            # 把 debug 产物时间戳刷新，证明选择结果与 mtime 无关。
            root.joinpath(*SPECTER_EXE_CANDIDATES[-1]).touch()
            self.assertEqual(
                resolve_specter_exe(root), root.joinpath(*SPECTER_EXE_CANDIDATES[0])
            )

    def test_falls_back_in_order_and_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertIsNone(resolve_specter_exe(root))
            _touch(root.joinpath(*SPECTER_EXE_CANDIDATES[2]))
            self.assertEqual(
                resolve_specter_exe(root), root.joinpath(*SPECTER_EXE_CANDIDATES[2])
            )
            _touch(root.joinpath(*SPECTER_EXE_CANDIDATES[1]))
            self.assertEqual(
                resolve_specter_exe(root), root.joinpath(*SPECTER_EXE_CANDIDATES[1])
            )


class CommandTests(unittest.TestCase):
    """回调地址与启动参数。"""

    def test_callback_url(self):
        self.assertEqual(
            build_callback_url("127.0.0.1", 19200), "http://127.0.0.1:19200"
        )

    def test_callback_url_ipv6_literals_are_bracketed_once(self):
        # 裸 IPv6 字面量自动补方括号；已带方括号的不重复包。
        self.assertEqual(build_callback_url("::1", 19200), "http://[::1]:19200")
        self.assertEqual(
            build_callback_url("fe80::1", 443), "http://[fe80::1]:443"
        )
        self.assertEqual(
            build_callback_url("[::1]", 19200), "http://[::1]:19200"
        )
        # IPv4 与主机名行为保持不变。
        self.assertEqual(
            build_callback_url("example.com", 8080), "http://example.com:8080"
        )

    def test_command_flags_and_defaults(self):
        exe = Path("specter.exe")
        self.assertEqual(
            build_specter_command(
                exe,
                "http://127.0.0.1:19200",
                sleep_delay_ms=250,
                sleep_jitter=5,
            ),
            [
                "specter.exe",
                "--callback-url",
                "http://127.0.0.1:19200",
                "--sleep-delay-ms",
                "250",
                "--sleep-jitter",
                "5",
            ],
        )
        self.assertEqual(
            build_specter_command(exe, "http://127.0.0.1:19200"),
            [
                "specter.exe",
                "--callback-url",
                "http://127.0.0.1:19200",
                "--sleep-delay-ms",
                "1000",
                "--sleep-jitter",
                "0",
            ],
        )

    def test_listener_pub_key_is_prepended(self):
        """传公钥时插在回调地址之后、睡眠参数之前；不传时列表一字不变。"""
        exe = Path("specter.exe")
        self.assertEqual(
            build_specter_command(
                exe,
                "http://127.0.0.1:19200",
                listener_pub_key="BASE64KEY==",
                sleep_delay_ms=250,
                sleep_jitter=5,
            ),
            [
                "specter.exe",
                "--callback-url",
                "http://127.0.0.1:19200",
                "--listener-pub-key",
                "BASE64KEY==",
                "--sleep-delay-ms",
                "250",
                "--sleep-jitter",
                "5",
            ],
        )


class SqliteCountTests(unittest.TestCase):
    """辅助计数：能读就返回行数，读不到一律 None。"""

    def test_counts_rows_and_handles_missing_or_bad_db(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = root / "profile.sqlite"
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.execute("CREATE TABLE ts_agents (agent_id TEXT PRIMARY KEY)")
                conn.executemany(
                    "INSERT INTO ts_agents VALUES (?)", [("a",), ("b",)]
                )
                conn.commit()
            self.assertEqual(count_agents_in_sqlite(db), 2)

            self.assertIsNone(count_agents_in_sqlite(root / "missing.sqlite"))

            bad = root / "bad.sqlite"
            with contextlib.closing(sqlite3.connect(bad)) as conn:
                conn.execute("CREATE TABLE other (x INTEGER)")
                conn.commit()
            self.assertIsNone(count_agents_in_sqlite(bad))


class WaitForEstablishedTests(unittest.TestCase):
    """轮询分支：命中即返回，超时抛 ScenarioFailed。"""

    def test_returns_on_first_hit(self):
        calls: list[int] = []

        def counter(port: int) -> int:
            calls.append(port)
            return 1

        self.assertEqual(
            wait_for_established(19200, timeout=1.0, interval=0.01, counter=counter),
            1,
        )
        self.assertEqual(calls, [19200])

    def test_timeout_raises(self):
        def counter(port: int) -> int:
            return 0

        with self.assertRaises(ScenarioFailed):
            wait_for_established(19200, timeout=0.05, interval=0.01, counter=counter)


class InjectListenerLegacyModeTests(unittest.TestCase):
    """LegacyMode 注入：落在 Listeners.Http 内、幂等、缺块报错。"""

    # 最小可用片段：嵌套层级与真实 autotest profile 一致，只是字段更少。
    _PROFILE = (
        "Listeners {\n"
        "    Http {\n"
        '        Name     = "default"\n'
        "        PortBind = 19200\n"
        "    }\n"
        "}\n"
    )

    def test_inserts_inside_http_block(self):
        injected = inject_listener_legacy_mode(self._PROFILE)
        # 位置判据：必须位于 Http 左括号之后、配对的右括号之前。
        http_open = injected.index("Http {")
        legacy_index = injected.index("LegacyMode")
        self.assertLess(http_open, legacy_index)
        self.assertLess(legacy_index, injected.rindex("}"))
        # 注入不能破坏原有的端口字段。
        self.assertEqual(parse_profile_listener_port(injected), 19200)

    def test_is_idempotent(self):
        once = inject_listener_legacy_mode(self._PROFILE)
        twice = inject_listener_legacy_mode(once)
        self.assertEqual(twice, once)
        self.assertEqual(once.count("LegacyMode"), 1)

    def test_ignores_commented_legacy_mode(self):
        # 注释里的 LegacyMode 不生效，仍要补一行真正的赋值。
        text = self._PROFILE.replace(
            "        PortBind = 19200\n",
            "        # LegacyMode = true\n        PortBind = 19200\n",
        )
        injected = inject_listener_legacy_mode(text)
        self.assertIn("# LegacyMode = true", injected)
        self.assertIn("\n        LegacyMode = true\n", injected)

    def test_missing_blocks_raise(self):
        with self.assertRaises(ValueError):
            inject_listener_legacy_mode("Teamserver {\n    Port = 1\n}\n")
        with self.assertRaises(ValueError):
            inject_listener_legacy_mode("Listeners {\n    Http2 {\n    }\n}\n")


class WaitForAgentRowTests(unittest.TestCase):
    """ts_agents 轮询：None 表示还没到时候，命中返回行数，超时抛错。"""

    def test_returns_when_row_appears(self):
        counts = iter([None, 0, 2])

        def counter(_db_path):
            return next(counts)

        self.assertEqual(
            wait_for_agent_row("unused", timeout=1.0, interval=0.01, counter=counter),
            2,
        )

    def test_timeout_when_never_readable(self):
        with self.assertRaises(ScenarioFailed):
            wait_for_agent_row(
                "unused",
                timeout=0.05,
                interval=0.01,
                counter=lambda _db_path: None,
            )

    def test_timeout_reports_last_zero_count(self):
        with self.assertRaises(ScenarioFailed) as caught:
            wait_for_agent_row(
                "unused",
                timeout=0.05,
                interval=0.01,
                counter=lambda _db_path: 0,
            )
        self.assertIn("最后一次计数 0", str(caught.exception))

class TailTextTests(unittest.TestCase):
    """失败诊断用的尾部读取。"""

    def test_keeps_last_lines_and_tolerates_missing_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "a.log"
            path.write_text("\n".join(str(i) for i in range(10)), encoding="utf-8")
            self.assertEqual(tail_text(path, max_lines=3), "7\n8\n9")
            self.assertEqual(tail_text(Path(tmp) / "missing.log"), "")


if __name__ == "__main__":
    unittest.main()