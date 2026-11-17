"""
Unit tests for env.toml / targets.toml schema validation (lib.config).
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.config import (
    ConfigError,
    load_env,
    load_targets,
    parse_env_config,
    parse_targets_config,
    timeouts_for_unit_tests,
    validate_env_dict,
    validate_targets_dict,
)


def _minimal_valid_env() -> dict:
    return {
        "server": {
            "url": "wss://127.0.0.1:40056",
            "rest_url": "https://127.0.0.1:40056",
        },
        "operator": {
            "username": "test-operator",
            "password": "changeme",
            "api_key": "test-api-key",
        },
        "timeouts": {
            "agent_checkin": 60,
            "command_output": 30,
            "agent_disconnect": 30,
            "screenshot_loot": 30,
            "max_cli_subprocess_secs": 120,
        },
        "listeners": {
            "linux_port": 19081,
            "windows_port": 19082,
            "payload_build_port": 19080,
            "protocol_probe_port": 19090,
            "interop_win_port": 19091,
            "interop_lin_port": 19092,
            "stress_demon_port": 19093,
            "stress_phantom_port": 19094,
        },
        "agents": {"available": ["demon"]},
    }


def _minimal_valid_targets() -> dict:
    return {
        "linux": {
            "host": "10.0.0.1",
            "port": 22,
            "user": "u",
            "work_dir": "/tmp/rc",
            "key": "/home/u/.ssh/k",
        },
        "windows": {
            "host": "10.0.0.2",
            "port": 22,
            "user": "u",
            "work_dir": "C:\\Temp\\rc",
            "key": "/home/u/.ssh/k",
        },
    }


class TestValidateEnvDict(unittest.TestCase):
    def test_minimal_valid(self) -> None:
        validate_env_dict(_minimal_valid_env())

    def test_parse_returns_dataclass(self) -> None:
        cfg = parse_env_config(_minimal_valid_env())
        self.assertEqual(cfg.server.url, "wss://127.0.0.1:40056")
        self.assertEqual(cfg.agents.available, ["demon"])
        self.assertIsNone(cfg.kerberos)
        self.assertEqual(cfg.timeouts.listener_startup, 5.0)
        self.assertEqual(cfg.timeouts.poll_interval, 2.0)
        self.assertEqual(cfg.timeouts.ssh_connect, 10.0)

    def test_agent_checkin_secs_alias(self) -> None:
        raw = _minimal_valid_env()
        del raw["timeouts"]["agent_checkin"]
        del raw["timeouts"]["command_output"]
        raw["timeouts"]["agent_checkin_secs"] = 60
        raw["timeouts"]["command_output_secs"] = 30
        cfg = parse_env_config(raw)
        self.assertEqual(cfg.timeouts.agent_checkin, 60.0)
        self.assertEqual(cfg.timeouts.command_output, 30.0)

    def test_timeout_pair_conflict_errors(self) -> None:
        raw = _minimal_valid_env()
        raw["timeouts"]["agent_checkin_secs"] = 60
        raw["timeouts"]["agent_checkin"] = 99
        with self.assertRaises(ConfigError) as ctx:
            parse_env_config(raw)
        self.assertIn("agent_checkin_secs", str(ctx.exception))

    def test_timeouts_for_unit_tests(self) -> None:
        t = timeouts_for_unit_tests()
        self.assertEqual(t.poll_interval, 2.0)
        self.assertEqual(t.stress_concurrent_checkin, 45.0)
        self.assertEqual(t.inter_scenario_drain_secs, 5.0)

    def test_inter_scenario_drain_default(self) -> None:
        cfg = parse_env_config(_minimal_valid_env())
        self.assertEqual(cfg.timeouts.inter_scenario_drain_secs, 5.0)

    def test_inter_scenario_drain_custom(self) -> None:
        raw = _minimal_valid_env()
        raw["timeouts"]["inter_scenario_drain_secs"] = 10
        cfg = parse_env_config(raw)
        self.assertEqual(cfg.timeouts.inter_scenario_drain_secs, 10.0)

    def test_inter_scenario_drain_in_env_dict(self) -> None:
        from lib.config import timeouts_to_env_dict

        t = timeouts_for_unit_tests()
        d = timeouts_to_env_dict(t)
        self.assertIn("inter_scenario_drain_secs", d)
        self.assertEqual(d["inter_scenario_drain_secs"], 5.0)

    def test_unknown_top_level_key(self) -> None:
        raw = _minimal_valid_env()
        raw["typo_section"] = {}
        with self.assertRaises(ConfigError) as ctx:
            validate_env_dict(raw)
        self.assertIn("typo_section", str(ctx.exception))

    def test_unknown_server_key(self) -> None:
        raw = _minimal_valid_env()
        raw["server"]["ur"] = "x"
        with self.assertRaises(ConfigError) as ctx:
            validate_env_dict(raw)
        self.assertIn("[server]", str(ctx.exception))
        self.assertIn("ur", str(ctx.exception))

    def test_missing_operator_api_key(self) -> None:
        raw = _minimal_valid_env()
        del raw["operator"]["api_key"]
        with self.assertRaises(ConfigError) as ctx:
            validate_env_dict(raw)
        self.assertIn("api_key", str(ctx.exception))

    def test_committed_env_toml_loads(self) -> None:
        path = Path(__file__).parent.parent / "config" / "env.toml"
        if not path.is_file():
            self.skipTest("config/env.toml not present")
        env = load_env(path)
        self.assertIn("server", env)
        self.assertIsInstance(env["agents"]["available"], list)

    def test_kerberos_optional_disabled(self) -> None:
        raw = _minimal_valid_env()
        raw["kerberos"] = {"enabled": False}
        validate_env_dict(raw)
        cfg = parse_env_config(raw)
        assert cfg.kerberos is not None
        self.assertFalse(cfg.kerberos.enabled)

    def test_kerberos_enabled_requires_fields(self) -> None:
        raw = _minimal_valid_env()
        raw["kerberos"] = {"enabled": True}
        with self.assertRaises(ConfigError) as ctx:
            validate_env_dict(raw)
        self.assertIn("domain_realm", str(ctx.exception))

    def test_kerberos_enabled_ok(self) -> None:
        raw = _minimal_valid_env()
        raw["kerberos"] = {
            "enabled": True,
            "domain_realm": "CONTOSO.COM",
            "account_name": "alice",
            "expected_groups": ["Domain Users"],
            "expected_impersonation_level": "Identification",
        }
        validate_env_dict(raw)
        cfg = parse_env_config(raw)
        assert cfg.kerberos is not None
        self.assertTrue(cfg.kerberos.enabled)
        self.assertEqual(cfg.kerberos.domain_realm, "CONTOSO.COM")
        self.assertEqual(cfg.kerberos.account_name, "alice")
        self.assertEqual(cfg.kerberos.expected_groups, ["Domain Users"])


    def test_app_section_optional(self) -> None:
        cfg = parse_env_config(_minimal_valid_env())
        self.assertIsNone(cfg.app)

    def test_app_section_parsed(self) -> None:
        raw = _minimal_valid_env()
        raw["app"] = {
            "host": "127.0.0.1",
            "image_name": "SmartLink.exe",
            "ssh_user": "ops",
            "ssh_port": 2222,
            "ssh_key": "/home/ops/.ssh/id_ed25519",
            "cpu_limit_pct": 70,
            "rss_limit_mb": 4096,
            "log_file": "/tmp/smartlink.log",
        }
        cfg = parse_env_config(raw)
        assert cfg.app is not None
        self.assertEqual(cfg.app.host, "127.0.0.1")
        self.assertEqual(cfg.app.image_name, "SmartLink.exe")
        self.assertEqual(cfg.app.ssh_user, "ops")
        self.assertEqual(cfg.app.ssh_port, 2222)
        self.assertEqual(cfg.app.ssh_key, "/home/ops/.ssh/id_ed25519")
        self.assertEqual(cfg.app.cpu_limit_pct, 70.0)
        self.assertEqual(cfg.app.rss_limit_mb, 4096.0)
        self.assertEqual(cfg.app.log_file, "/tmp/smartlink.log")

    def test_app_injected_runtime_keys_are_accepted(self) -> None:
        # test.py 会在场景开跑前往 app 段注入 exe/profile（命令行覆盖）。
        # 校验一旦被调到注入之后，这两个键不应被当成未知键。
        raw = _minimal_valid_env()
        raw["app"] = {"exe": "target/release/SmartLink.exe", "profile": "p.yaotl"}
        validate_env_dict(raw)

    def test_app_unknown_key(self) -> None:
        raw = _minimal_valid_env()
        raw["app"] = {"imagename": "SmartLink.exe"}
        with self.assertRaises(ConfigError) as ctx:
            validate_env_dict(raw)
        self.assertIn("[app]", str(ctx.exception))
        self.assertIn("imagename", str(ctx.exception))

    def test_app_ssh_port_must_be_int(self) -> None:
        raw = _minimal_valid_env()
        raw["app"] = {"ssh_port": "22"}
        with self.assertRaises(ConfigError) as ctx:
            validate_env_dict(raw)
        self.assertIn("[app].ssh_port", str(ctx.exception))

class TestValidateTargetsDict(unittest.TestCase):
    def test_minimal_valid(self) -> None:
        validate_targets_dict(_minimal_valid_targets())

    def test_unknown_stanza(self) -> None:
        raw = _minimal_valid_targets()
        raw["macos"] = {"host": "h"}
        with self.assertRaises(ConfigError) as ctx:
            validate_targets_dict(raw)
        self.assertIn("macos", str(ctx.exception))

    def test_linux_missing_key(self) -> None:
        raw = _minimal_valid_targets()
        del raw["linux"]["key"]
        with self.assertRaises(ConfigError) as ctx:
            validate_targets_dict(raw)
        self.assertIn("key", str(ctx.exception))

    def test_parse_returns_dataclass(self) -> None:
        cfg = parse_targets_config(_minimal_valid_targets())
        assert cfg.linux is not None
        self.assertEqual(cfg.linux.host, "10.0.0.1")
        assert cfg.windows is not None
        self.assertEqual(cfg.windows.platform, "windows")

    def test_optional_windows2(self) -> None:
        raw = _minimal_valid_targets()
        raw["windows2"] = {
            "host": "10.0.0.3",
            "port": 22,
            "user": "u",
            "work_dir": "C:\\Temp\\rc",
            "key": "/k",
        }
        validate_targets_dict(raw)
        cfg = parse_targets_config(raw)
        assert cfg.windows2 is not None
        self.assertEqual(cfg.windows2.platform, "windows")

    def test_platform_defaults_to_linux(self) -> None:
        cfg = parse_targets_config(_minimal_valid_targets())
        assert cfg.linux is not None
        self.assertEqual(cfg.linux.platform, "linux")

    def test_platform_windows_accepted(self) -> None:
        raw = _minimal_valid_targets()
        raw["windows"]["platform"] = "windows"
        cfg = parse_targets_config(raw)
        assert cfg.windows is not None
        self.assertEqual(cfg.windows.platform, "windows")

    def test_windows_stanza_defaults_platform_windows_when_key_omitted(self) -> None:
        raw = _minimal_valid_targets()
        assert "platform" not in raw["windows"]
        cfg = parse_targets_config(raw)
        assert cfg.windows is not None
        self.assertEqual(cfg.windows.platform, "windows")

    def test_linux_stanza_unc_work_dir_infer_windows_when_platform_omitted(self) -> None:
        raw = _minimal_valid_targets()
        raw["linux"]["work_dir"] = "\\\\srv\\share\\rc"
        del raw["windows"]
        cfg = parse_targets_config(raw)
        assert cfg.linux is not None
        self.assertEqual(cfg.linux.platform, "windows")

    def test_platform_linux_explicit(self) -> None:
        raw = _minimal_valid_targets()
        raw["linux"]["platform"] = "linux"
        cfg = parse_targets_config(raw)
        assert cfg.linux is not None
        self.assertEqual(cfg.linux.platform, "linux")

    def test_platform_invalid_value_raises(self) -> None:
        raw = _minimal_valid_targets()
        raw["linux"]["platform"] = "macos"
        with self.assertRaises(ConfigError) as ctx:
            parse_targets_config(raw)
        self.assertIn("platform", str(ctx.exception))
        self.assertIn("macos", str(ctx.exception))

    # 非分页池阈值覆盖：本机开发机基线高于测试 VM，需要能按目标放宽或关闭该项判定。
    def test_np_pool_threshold_defaults_to_none(self) -> None:
        cfg = parse_targets_config(_minimal_valid_targets())
        assert cfg.windows is not None
        self.assertIsNone(cfg.windows.np_pool_threshold_bytes)

    def test_np_pool_threshold_zero_disables_check(self) -> None:
        raw = _minimal_valid_targets()
        raw["windows"]["np_pool_threshold_bytes"] = 0
        cfg = parse_targets_config(raw)
        assert cfg.windows is not None
        self.assertEqual(cfg.windows.np_pool_threshold_bytes, 0)

    def test_np_pool_threshold_positive_accepted(self) -> None:
        raw = _minimal_valid_targets()
        raw["windows"]["np_pool_threshold_bytes"] = 900_000_000
        cfg = parse_targets_config(raw)
        assert cfg.windows is not None
        self.assertEqual(cfg.windows.np_pool_threshold_bytes, 900_000_000)

    def test_np_pool_threshold_negative_raises(self) -> None:
        raw = _minimal_valid_targets()
        raw["windows"]["np_pool_threshold_bytes"] = -1
        with self.assertRaises(ConfigError) as ctx:
            parse_targets_config(raw)
        self.assertIn("np_pool_threshold_bytes", str(ctx.exception))

    def test_np_pool_threshold_non_integer_raises(self) -> None:
        raw = _minimal_valid_targets()
        raw["windows"]["np_pool_threshold_bytes"] = "350000000"
        with self.assertRaises(ConfigError) as ctx:
            parse_targets_config(raw)
        self.assertIn("np_pool_threshold_bytes", str(ctx.exception))

    def test_platform_non_c_drive_windows_target(self) -> None:
        """D:\\ work_dir is valid when platform='windows' is explicit."""
        raw = _minimal_valid_targets()
        raw["windows"]["work_dir"] = "D:\\Workdir\\rc"
        raw["windows"]["platform"] = "windows"
        cfg = parse_targets_config(raw)
        assert cfg.windows is not None
        self.assertEqual(cfg.windows.platform, "windows")
        self.assertEqual(cfg.windows.work_dir, "D:\\Workdir\\rc")


class TestLoadTargetsFile(unittest.TestCase):
    def test_missing_file_returns_empty_dict(self) -> None:
        path = Path("/nonexistent/targets-9f3a.toml")
        self.assertEqual(load_targets(path), {})


class TestLoadEnvFile(unittest.TestCase):
    def test_load_env_seeds_from_example_when_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            config_dir = Path(tmpdir)
            example = config_dir / "env.toml.example"
            target = config_dir / "env.toml"
            example.write_text(
                """
[server]
url = "wss://127.0.0.1:40056"
rest_url = "https://127.0.0.1:40056"

[operator]
username = "u"
password = "p"
api_key = "k"

[timeouts]
agent_checkin = 60
command_output = 30
agent_disconnect = 30
screenshot_loot = 30
max_cli_subprocess_secs = 120

[listeners]
linux_port = 19081
windows_port = 19082
payload_build_port = 19080
protocol_probe_port = 19090
interop_win_port = 19091
interop_lin_port = 19092
stress_demon_port = 19093
stress_phantom_port = 19094

[agents]
available = ["demon"]
""",
                encoding="utf-8",
            )
            self.assertFalse(target.exists())
            loaded = load_env(target)
            self.assertTrue(target.is_file())
            self.assertEqual(loaded["operator"]["api_key"], "k")

    def test_load_env_missing_with_no_example_raises(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            target = Path(tmpdir) / "env.toml"
            with self.assertRaises(FileNotFoundError):
                load_env(target)

    def test_load_env_validates(self) -> None:
        with tempfile.NamedTemporaryFile(suffix=".toml", delete=False, mode="wb") as tmp:
            path = Path(tmp.name)
        try:
            toml_text = """
[server]
url = "wss://127.0.0.1:40056"
rest_url = "https://127.0.0.1:40056"

[operator]
username = "u"
password = "p"
api_key = "k"

[timeouts]
agent_checkin = 60
command_output = 30
agent_disconnect = 30
screenshot_loot = 30
max_cli_subprocess_secs = 120

[listeners]
linux_port = 19081
windows_port = 19082
payload_build_port = 19080
protocol_probe_port = 19090
interop_win_port = 19091
interop_lin_port = 19092
stress_demon_port = 19093
stress_phantom_port = 19094

[agents]
available = ["demon"]
"""
            path.write_text(toml_text, encoding="utf-8")
            loaded = load_env(path)
            self.assertEqual(loaded["operator"]["api_key"], "k")
        finally:
            path.unlink(missing_ok=True)


if __name__ == "__main__":
    unittest.main()

