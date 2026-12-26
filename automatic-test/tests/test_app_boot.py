"""
lib/app_boot.py 的单元测试。

覆盖 profile 文本解析（端口 / Logging）、Logging 注入、日志文件筛选、回连
计数解析、端口占用探测与进程回收。全部用例只碰本机临时目录和临时进程，
不依赖正在运行的 SmartLink.exe。
"""

from __future__ import annotations

import contextlib
import json
import os
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib import wait as wait_mod
from lib.app_boot import (
    assert_custom_protocol_url,
    classify_webview_url,
    count_established_from_netstat,
    count_established_from_ss,
    extract_page_url,
    find_new_log_files,
    inject_logging_block,
    is_release_build,
    parse_profile_listener_port,
    parse_profile_logging,
    port_in_use,
    read_webview_url,
    seed_listener_row,
    stop_process,
    wait_for_log_line,
    wait_for_port_or_exit,
)
from lib.wait import ScenarioFailed

# 与 profiles/autotest.yaotl 同构的最小 profile：Teamserver + Http listener。
SAMPLE_PROFILE = """Teamserver {
    Host = "127.0.0.1"
    Port = 40156
}

Listeners {
    Http {
        Name     = "default"
        PortBind = 19200
        PortConn = 19200
    }
}
"""


def _bind_listening_port() -> tuple[socket.socket, int]:
    """绑定一个临时监听端口，返回 (socket, port)，由调用方负责关闭。"""
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    return srv, srv.getsockname()[1]


class TestParseProfile(unittest.TestCase):
    def test_reads_http_port_bind(self) -> None:
        self.assertEqual(parse_profile_listener_port(SAMPLE_PROFILE), 19200)

    def test_missing_port_bind_raises(self) -> None:
        text = SAMPLE_PROFILE.replace("        PortBind = 19200\n", "")
        with self.assertRaises(ValueError):
            parse_profile_listener_port(text)

    def test_missing_listeners_raises(self) -> None:
        text = SAMPLE_PROFILE.split("Listeners {")[0]
        with self.assertRaises(ValueError):
            parse_profile_listener_port(text)

    def test_port_out_of_range_raises(self) -> None:
        text = SAMPLE_PROFILE.replace("PortBind = 19200", "PortBind = 0")
        with self.assertRaises(ValueError):
            parse_profile_listener_port(text)

    def test_quoted_port_bind_is_accepted(self) -> None:
        text = SAMPLE_PROFILE.replace('PortBind = 19200', 'PortBind = "19301"')
        self.assertEqual(parse_profile_listener_port(text), 19301)

    def test_commented_blocks_are_ignored(self) -> None:
        text = (
            "# Teamserver {\n"
            "    PortBind = 1\n"
            "}\n"
            "# Listeners { Http { PortBind = 2 } }\n"
            + SAMPLE_PROFILE.replace("PortBind = 19200", "PortBind = 19302")
        )
        self.assertEqual(parse_profile_listener_port(text), 19302)

    def test_string_content_does_not_confuse_parser(self) -> None:
        text = SAMPLE_PROFILE.replace(
            'Host = "127.0.0.1"', 'Host = "127.0.0.1"  # 右花括号 } 在注释里'
        )
        self.assertEqual(parse_profile_listener_port(text), 19200)

    def test_logging_absent_returns_none(self) -> None:
        self.assertIsNone(parse_profile_logging(SAMPLE_PROFILE))


class TestInjectLogging(unittest.TestCase):
    def test_injects_inside_teamserver_and_round_trips(self) -> None:
        text = inject_logging_block(SAMPLE_PROFILE, r"D:\run\logs", "master-smoke")
        self.assertIn('Directory = "D:/run/logs"', text)
        self.assertIn('Prefix = "master-smoke"', text)
        # 不传 log_format 时保持人读格式，避免旧场景日志突然变成 JSON。
        self.assertIn('Format = "Pretty"', text)
        # Logging 必须落在 Teamserver 块内部，否则 Rust 侧读不到。
        self.assertLess(text.index("Logging {"), text.index('Host = "127.0.0.1"'))
        directory, prefix, rotation = parse_profile_logging(text)
        self.assertEqual(directory, "D:/run/logs")
        self.assertEqual(prefix, "master-smoke")
        self.assertEqual(rotation, "Never")
        # 注入不能破坏原有 listener 块。
        self.assertEqual(parse_profile_listener_port(text), 19200)

    def test_existing_logging_raises(self) -> None:
        once = inject_logging_block(SAMPLE_PROFILE, "C:/tmp/logs", "smoke")
        with self.assertRaises(ValueError):
            inject_logging_block(once, "C:/tmp/logs2", "smoke2")

    def test_missing_teamserver_raises(self) -> None:
        with self.assertRaises(ValueError):
            inject_logging_block("Listeners { Http { PortBind = 19200 } }", "C:/tmp", "x")

    def test_quotes_and_backslashes_are_escaped(self) -> None:
        text = inject_logging_block(SAMPLE_PROFILE, r"C:\a b", 'pre"fix')
        self.assertIn(r'Prefix = "pre\"fix"', text)

    def test_format_can_be_json(self) -> None:
        """结构化断言（如 fields.public_key）需要每行一条 JSON。"""
        text = inject_logging_block(
            SAMPLE_PROFILE, "C:/tmp/logs", "kcp", log_format="Json"
        )
        self.assertIn('Format = "Json"', text)
        self.assertNotIn('Format = "Pretty"', text)


class TestLogFiles(unittest.TestCase):
    def test_find_new_log_files_filters_prefix_and_mtime(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            old = base / "master-old.log"
            fresh = base / "master-new.log"
            other = base / "other-new.log"
            for path in (old, fresh, other):
                path.write_text("x\n", encoding="utf-8")
            stale = time.time() - 120
            os.utime(old, (stale, stale))
            found = find_new_log_files(base, "master-", since=time.time() - 5)
            self.assertEqual([path.name for path in found], ["master-new.log"])

    def test_find_new_log_files_missing_dir_returns_empty(self) -> None:
        self.assertEqual(find_new_log_files("no/such/dir", "master-", 0.0), [])

    def test_wait_for_log_line_finds_needle(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            log = base / "master-smoke-20260101-000000-1234.00.log"
            log.write_text("启动中\nSmartLink 单进程核心已启动\n", encoding="utf-8")
            hit = wait_for_log_line(
                base, "master-smoke", "SmartLink 单进程核心已启动",
                since=time.time() - 5, timeout=1.0,
            )
            self.assertEqual(hit, log)

    def test_wait_for_log_line_times_out(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(wait_mod.TimeoutError):
                wait_for_log_line(
                    Path(tmp), "master-smoke", "不存在的内容",
                    since=time.time() - 5, timeout=0.3,
                )


class TestConnectionCounting(unittest.TestCase):
    NETSTAT_SAMPLE = (
        "  TCP    127.0.0.1:19200        127.0.0.1:52344        ESTABLISHED     4242\n"
        "  TCP    127.0.0.1:19200        127.0.0.1:52345        ESTABLISHED     4243\n"
        "  TCP    127.0.0.1:40156        127.0.0.1:52346        ESTABLISHED     4244\n"
        "  TCP    0.0.0.0:19200          0.0.0.0:0              LISTENING       4245\n"
        "  UDP    0.0.0.0:19200          *:*                                     4246\n"
    )

    SS_SAMPLE = (
        "State  Recv-Q Send-Q Local Address:Port  Peer Address:Port\n"
        "ESTAB  0      0      127.0.0.1:19200     127.0.0.1:52344\n"
        "ESTAB  0      0      127.0.0.1:40156     127.0.0.1:52345\n"
        "ESTAB  0      0      [::1]:19200         [::1]:52346\n"
        "LISTEN 0      128    0.0.0.0:19200       0.0.0.0:*\n"
    )

    def test_netstat_counts_only_matching_established_tcp(self) -> None:
        self.assertEqual(count_established_from_netstat(self.NETSTAT_SAMPLE, 19200), 2)
        self.assertEqual(count_established_from_netstat(self.NETSTAT_SAMPLE, 40156), 1)

    def test_ss_counts_only_matching_established(self) -> None:
        self.assertEqual(count_established_from_ss(self.SS_SAMPLE, 19200), 2)
        self.assertEqual(count_established_from_ss(self.SS_SAMPLE, 40156), 1)

    def test_empty_output_counts_zero(self) -> None:
        self.assertEqual(count_established_from_netstat("", 19200), 0)
        self.assertEqual(count_established_from_ss("", 19200), 0)


class TestProcessHelpers(unittest.TestCase):
    def test_port_in_use_detects_bound_socket(self) -> None:
        srv, port = _bind_listening_port()
        try:
            self.assertTrue(port_in_use(port))
        finally:
            srv.close()
        self.assertFalse(port_in_use(port))

    def test_wait_for_port_or_exit_reports_early_exit(self) -> None:
        proc = subprocess.Popen([sys.executable, "-c", "import sys; sys.exit(3)"])
        try:
            with self.assertRaises(ScenarioFailed) as ctx:
                wait_for_port_or_exit(proc, "127.0.0.1", 1, timeout=5.0)
            self.assertIn("3", str(ctx.exception))
        finally:
            proc.wait(timeout=5)

    def test_wait_for_port_or_exit_accepts_ipv6_literal(self) -> None:
        try:
            srv = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
            srv.bind(("::1", 0))
            # 两次探测各占一个未 accept 的连接，backlog 给足避免第二次被拒。
            srv.listen(4)
        except OSError as exc:
            self.skipTest(f"当前环境 IPv6 回环不可用: {exc}")
        port = srv.getsockname()[1]
        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        try:
            # 裸地址与带方括号两种 IPv6 写法都应识别为 AF_INET6 并连通。
            wait_for_port_or_exit(proc, "::1", port, timeout=5.0)
            wait_for_port_or_exit(proc, "[::1]", port, timeout=5.0)
        finally:
            proc.terminate()
            proc.wait(timeout=5)
            srv.close()

    def test_stop_process_terminates_running_child(self) -> None:
        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        returncode = stop_process(proc, timeout=5.0)
        self.assertIsNotNone(returncode)
        self.assertIsNotNone(proc.poll())


class TestWebviewUrlProbe(unittest.TestCase):
    """覆盖 custom-protocol 运行期判别的纯函数与超时路径。

    这些用例不发真实导航：CDP 目标列表用固定 JSON 样例，超时用例只连一个
    刚被释放的本机端口，确认 0.5 秒预算内抛 ScenarioFailed 而不是静默返回。
    """

    # WebView2 /json 的典型形态：worker 在前，page 在后。
    CDP_TARGETS = [
        {"type": "worker", "url": "http://tauri.localhost/assets/worker.js"},
        {"type": "page", "url": "http://tauri.localhost/"},
    ]

    def test_extract_page_url_skips_non_page_targets(self) -> None:
        self.assertEqual(
            extract_page_url(self.CDP_TARGETS), "http://tauri.localhost/"
        )

    def test_extract_page_url_rejects_non_list_payload(self) -> None:
        self.assertIsNone(extract_page_url({"type": "page"}))
        self.assertIsNone(extract_page_url(None))

    def test_extract_page_url_returns_none_without_page(self) -> None:
        self.assertIsNone(extract_page_url([{"type": "worker", "url": "x"}]))
        self.assertIsNone(extract_page_url([{"type": "page", "url": ""}]))

    def test_classify_webview_url_names_each_kind(self) -> None:
        self.assertEqual(classify_webview_url("http://localhost:1420/"), "devurl")
        self.assertEqual(
            classify_webview_url("http://tauri.localhost/"), "custom-protocol"
        )
        self.assertEqual(classify_webview_url("https://example.com/"), "unknown")

    def test_assert_custom_protocol_url_rejects_devurl(self) -> None:
        with self.assertRaises(ScenarioFailed) as ctx:
            assert_custom_protocol_url("http://localhost:1420/")
        # 失败文案必须点出根因，便于照抄重建命令。
        self.assertIn("custom-protocol", str(ctx.exception))

    def test_assert_custom_protocol_url_accepts_embedded_resource(self) -> None:
        assert_custom_protocol_url("http://tauri.localhost/")
        assert_custom_protocol_url("http://tauri.localhost/index.html")

    def test_assert_custom_protocol_url_rejects_unknown_url(self) -> None:
        with self.assertRaises(ScenarioFailed):
            assert_custom_protocol_url("https://example.com/")

    def test_read_webview_url_times_out_without_listener(self) -> None:
        # 先绑再释放，拿到一个本机“几乎肯定没人监听”的端口号。
        srv, port = _bind_listening_port()
        srv.close()
        started = time.monotonic()
        with self.assertRaises(ScenarioFailed) as ctx:
            read_webview_url(port, timeout=0.5, interval=0.05)
        self.assertIn(str(port), str(ctx.exception))
        # 预算不能被无限突破：留 1 秒余量吸收调度抖动。
        self.assertLess(time.monotonic() - started, 1.5)

    def test_is_release_build_reads_parent_dir_name(self) -> None:
        self.assertTrue(is_release_build("target/release/SmartLink.exe"))
        self.assertFalse(is_release_build("target/debug/SmartLink.exe"))
        self.assertTrue(is_release_build("TARGET/RELEASE/SmartLink.exe"))


class TestSeedListenerRow(unittest.TestCase):
    """seed_listener_row 写出的 listener config：host_bind 默认值与 IPv6 透传。"""

    def _seed(self, **overrides):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "smartlink.sqlite"
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.execute(
                    "CREATE TABLE ts_listeners ("
                    "name TEXT PRIMARY KEY, protocol TEXT, config TEXT, "
                    "status TEXT, last_error TEXT)"
                )
                conn.commit()
            seed_listener_row(
                db,
                name="default",
                bind_port=19200,
                callback_host="::1",
                **overrides,
            )
            with contextlib.closing(sqlite3.connect(db)) as conn:
                row = conn.execute(
                    "SELECT protocol, config, status FROM ts_listeners WHERE name='default'"
                ).fetchone()
            self.assertIsNotNone(row)
            self.assertEqual(row[0], "http")
            self.assertEqual(row[2], "created")
            return json.loads(row[1])

    def test_default_host_bind_is_ipv4_wildcard(self):
        payload = self._seed()
        self.assertEqual(payload["protocol"], "http")
        self.assertEqual(payload["config"]["host_bind"], "0.0.0.0")

    def test_accepts_ipv6_host_bind_forms(self):
        for host_bind in ("::", "[::]"):
            with self.subTest(host_bind=host_bind):
                payload = self._seed(host_bind=host_bind)
                self.assertEqual(payload["config"]["host_bind"], host_bind)
                self.assertEqual(payload["config"]["hosts"], ["::1"])


if __name__ == "__main__":
    unittest.main()
