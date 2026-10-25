"""Unit tests for lib/listeners.py helpers."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.listeners import (
    AUTOTEST_LINUX_PHANTOM_LISTENER,
    AUTOTEST_WINDOWS_ARCHON_LISTENER,
    AUTOTEST_WINDOWS_DEMON_LISTENER,
    collect_env_listener_bind_ports,
    ensure_http_listener,
    http_listener_kwargs,
    normalize_callback_host_for_listener,
    resolve_listener_row_status,
)


class TestNormalizeCallbackHost(unittest.TestCase):
    def test_ipv4_strips_suffix_port(self) -> None:
        self.assertEqual(normalize_callback_host_for_listener("192.168.1.5:19081"), "192.168.1.5")

    def test_hostname_strips_suffix_port(self) -> None:
        self.assertEqual(normalize_callback_host_for_listener("c2.example.com:443"), "c2.example.com")

    def test_preserves_host_without_port(self) -> None:
        self.assertEqual(normalize_callback_host_for_listener("10.0.0.2"), "10.0.0.2")

    def test_bracket_ipv6_strips_port(self) -> None:
        self.assertEqual(
            normalize_callback_host_for_listener("[2001:db8::1]:8443"),
            "[2001:db8::1]",
        )

    def test_bracket_ipv6_without_port(self) -> None:
        self.assertEqual(normalize_callback_host_for_listener("[2001:db8::1]"), "[2001:db8::1]")


class TestHttpListenerKwargs(unittest.TestCase):
    def test_normalizes_callback_host(self) -> None:
        env = {"server": {"callback_host": "10.0.0.1:19999"}}
        kw = http_listener_kwargs(19182, env)
        self.assertEqual(kw["port"], 19182)
        self.assertEqual(kw["hosts"], "10.0.0.1")

    def test_sets_legacy_mode_for_demon(self) -> None:
        env: dict = {"server": {}}
        kw = http_listener_kwargs(19081, env, agent_type="demon")
        self.assertEqual(kw["legacy_mode"], True)

    def test_no_legacy_for_archon_listener(self) -> None:
        env: dict = {"server": {}}
        kw = http_listener_kwargs(19082, env, agent_type="archon")
        self.assertNotIn("legacy_mode", kw)


class TestListenerRowStatus(unittest.TestCase):
    def test_flat_status(self) -> None:
        self.assertEqual(resolve_listener_row_status({"name": "a", "status": "Running"}), "running")

    def test_nested_state(self) -> None:
        self.assertEqual(
            resolve_listener_row_status(
                {"name": "a", "state": {"status": "Stopped", "last_error": None}}
            ),
            "stopped",
        )

    def test_flat_takes_precedence(self) -> None:
        self.assertEqual(
            resolve_listener_row_status(
                {"name": "a", "status": "Created", "state": {"status": "Running"}}
            ),
            "created",
        )

    def test_empty(self) -> None:
        self.assertEqual(resolve_listener_row_status({}), "")


class TestEnvListenerBindPorts(unittest.TestCase):
    def test_collects_ints_from_listeners(self) -> None:
        env = {
            "listeners": {
                "linux_port": 19181,
                "windows_port": 19182,
                "dns_port": 15354,
                "smb_pipe": "redcell",
            }
        }
        self.assertEqual(collect_env_listener_bind_ports(env), frozenset({19181, 19182, 15354}))

    def test_missing_stanza(self) -> None:
        self.assertEqual(collect_env_listener_bind_ports({}), frozenset())


if __name__ == "__main__":
    unittest.main()


class TestSharedListenerNames(unittest.TestCase):
    """跨场景复用的 listener 名必须保持稳定，否则载荷缓存永远 miss。"""

    def test_names_are_stable_literals(self) -> None:
        self.assertEqual(AUTOTEST_WINDOWS_DEMON_LISTENER, "autotest-win-demon")
        self.assertEqual(AUTOTEST_WINDOWS_ARCHON_LISTENER, "autotest-win-archon")
        self.assertEqual(AUTOTEST_LINUX_PHANTOM_LISTENER, "autotest-linux-phantom")

    def test_names_are_distinct(self) -> None:
        names = {
            AUTOTEST_WINDOWS_DEMON_LISTENER,
            AUTOTEST_WINDOWS_ARCHON_LISTENER,
            AUTOTEST_LINUX_PHANTOM_LISTENER,
        }
        self.assertEqual(len(names), 3)


class TestEnsureHttpListener(unittest.TestCase):
    """ensure_http_listener 必须先清理同名残留，再创建并启动。"""

    def test_cleans_then_creates_then_starts(self) -> None:
        calls: list[tuple[str, str]] = []

        def record(name):
            def _fn(_cli, listener_name, *_args, **_kwargs):
                calls.append((name, listener_name))

            return _fn

        with (
            patch("lib.cli.listener_stop", side_effect=record("stop")),
            patch("lib.cli.listener_delete", side_effect=record("delete")),
            patch("lib.cli.listener_create", side_effect=record("create")) as create,
            patch("lib.cli.listener_start", side_effect=record("start")),
        ):
            ensure_http_listener(
                object(),
                "autotest-win-archon",
                19082,
                {"server": {"callback_host": "10.10.10.59:19082"}},
                log_prefix="  [test]",
            )

        self.assertEqual(
            [name for name, _ in calls],
            ["stop", "delete", "create", "start"],
        )
        self.assertTrue(all(listener == "autotest-win-archon" for _, listener in calls))
        # 回调地址里的 :port 必须被剥离，端口只来自 listener 参数。
        _, kwargs = create.call_args
        self.assertEqual(kwargs["port"], 19082)
        self.assertEqual(kwargs["hosts"], "10.10.10.59")

    def test_cleanup_failures_do_not_abort_creation(self) -> None:
        with (
            patch("lib.cli.listener_stop", side_effect=RuntimeError("not running")),
            patch("lib.cli.listener_delete", side_effect=RuntimeError("already gone")),
            patch("lib.cli.listener_create") as create,
            patch("lib.cli.listener_start") as start,
        ):
            ensure_http_listener(object(), "autotest-win-demon", 19083, {})
        create.assert_called_once()
        start.assert_called_once()
