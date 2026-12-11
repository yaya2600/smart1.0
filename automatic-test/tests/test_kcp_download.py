"""
lib/kcp_download.py 的单元测试。

只覆盖纯逻辑：JSON 日志取公钥、数据库回退、2515 统计、异常串、loot /
transfer 查询、CDP 参数校验。不拉起 node、不拉起 SmartLink。
"""

from __future__ import annotations

import contextlib
import json
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from lib.kcp_download import (
    assert_no_kcp_anomalies,
    count_kcp_2515,
    invoke_cdp_helper,
    new_agent_id_for_host,
    read_agent_ids_for_host,
    read_latest_agent_id,
    read_public_key_from_db,
    read_public_key_from_logs,
    read_transfer_row,
    resolve_cdp_runner,
    wait_for_download_loot,
)
from lib.wait import ScenarioFailed


def _json_line(message: str, **fields) -> str:
    """按真实日志结构造一行：message 与自定义字段都在 fields 里。"""
    payload = {"timestamp": "2026-11-22T12:00:00Z", "level": "INFO",
               "fields": {"message": message, **fields}}
    return json.dumps(payload, ensure_ascii=False)


def _write_db(db: Path) -> None:
    """建场景需要的最小表结构并灌一行数据。"""
    with contextlib.closing(sqlite3.connect(db)) as conn:
        conn.executescript(
            """
            CREATE TABLE ts_agents (agent_id INTEGER PRIMARY KEY);
            CREATE TABLE ts_loot (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                agent_id INTEGER NOT NULL,
                kind TEXT NOT NULL,
                storage_path TEXT,
                size_bytes INTEGER,
                file_path TEXT
            );
            CREATE TABLE ts_transfers (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                agent_id INTEGER NOT NULL,
                direction TEXT NOT NULL,
                local_path TEXT NOT NULL DEFAULT '',
                remote_path TEXT NOT NULL,
                size_bytes INTEGER,
                transferred_bytes INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                error TEXT,
                task_id TEXT,
                operator TEXT,
                created_at TEXT NOT NULL,
                finished_at TEXT
            );
            CREATE TABLE ts_listener_keypairs (
                listener_name TEXT PRIMARY KEY,
                secret_key_enc TEXT NOT NULL,
                public_key TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            """
        )
        conn.execute("INSERT INTO ts_agents VALUES (7)")
        conn.execute("INSERT INTO ts_agents VALUES (42)")
        conn.execute(
            "INSERT INTO ts_listener_keypairs VALUES ('default', 'enc', 'PK-DEFAULT', 0)"
        )
        conn.execute(
            "INSERT INTO ts_loot (agent_id, kind, storage_path, size_bytes, file_path) "
            "VALUES (42, 'download', 'C:/loot/0000002A-00000001-a.bin', 524288, 'x')"
        )
        conn.execute(
            "INSERT INTO ts_transfers (agent_id, direction, remote_path, size_bytes, "
            "transferred_bytes, status, created_at) "
            "VALUES (42, 'download', 'x', 524288, 524288, 'success', 'now')"
        )
        conn.commit()


class DatabaseHelperTests(unittest.TestCase):
    def test_latest_agent_id_and_transfer_row(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "db.sqlite"
            _write_db(db)
            self.assertEqual(read_latest_agent_id(db), 42)
            row = read_transfer_row(db, 42)
            self.assertIsNotNone(row)
            self.assertEqual(row["status"], "success")
            self.assertEqual(row["transferred_bytes"], 524288)
            self.assertIsNone(read_transfer_row(db, 999))
            self.assertIsNone(read_latest_agent_id(Path(tmp) / "missing.sqlite"))

    def test_agent_ids_for_host_filters_by_callback_address(self):
        """场景 36：按回连地址选 agent，不能让数值更大的残留 agent 顶上。"""
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "db.sqlite"
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.execute(
                    "CREATE TABLE ts_agents (agent_id INTEGER PRIMARY KEY, "
                    "external_ip TEXT, internal_ip TEXT)"
                )
                conn.executemany(
                    "INSERT INTO ts_agents VALUES (?, ?, ?)",
                    [
                        (2062889133, "127.0.0.1", "10.10.10.9"),
                        (1356457561, "10.10.10.63", "10.10.10.63"),
                        (3187796549, "127.0.0.1", "10.10.10.9"),
                    ],
                )
                conn.commit()
            self.assertEqual(
                read_agent_ids_for_host(db, "10.10.10.63"), [1356457561]
            )
            self.assertEqual(
                read_agent_ids_for_host(db, "127.0.0.1"),
                [2062889133, 3187796549],
            )
            self.assertEqual(read_agent_ids_for_host(db, "10.9.9.9"), [])
            self.assertEqual(
                read_agent_ids_for_host(
                    Path(tmp) / "missing.sqlite", "10.10.10.63"
                ),
                [],
            )

    def test_new_agent_id_for_host_requires_exactly_one_new_row(self):
        """场景 35/37：本场景只能新增一行 agent，0 行或 2 行都判失败。"""
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "db.sqlite"
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.execute(
                    "CREATE TABLE ts_agents (agent_id INTEGER PRIMARY KEY, "
                    "external_ip TEXT, internal_ip TEXT)"
                )
                conn.executemany(
                    "INSERT INTO ts_agents VALUES (?, ?, ?)",
                    [
                        (4256508665, "127.0.0.1", "10.10.10.9"),
                        (3164500681, "10.10.10.63", "10.10.10.63"),
                    ],
                )
                conn.commit()
            known = {4256508665}
            # 新增 0 行：不能退回最大 agent_id，直接失败。
            with self.assertRaises(ScenarioFailed):
                new_agent_id_for_host(db, "127.0.0.1", known)
            # 新增 2 行：无法判定该派谁，同样失败。
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.executemany(
                    "INSERT INTO ts_agents VALUES (?, ?, ?)",
                    [
                        (3249130495, "127.0.0.1", "10.10.10.9"),
                        (1874936186, "127.0.0.1", "10.10.10.9"),
                    ],
                )
                conn.commit()
            with self.assertRaises(ScenarioFailed):
                new_agent_id_for_host(db, "127.0.0.1", known)
            # 新增 1 行：只返回这一行，不受同 host 老 agent 数值更大影响。
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.execute(
                    "INSERT INTO ts_agents VALUES (?, ?, ?)",
                    (3999999999, "10.10.10.63", "10.10.10.63"),
                )
                conn.commit()
            self.assertEqual(
                new_agent_id_for_host(db, "10.10.10.63", {3164500681}),
                3999999999,
            )

    def test_public_key_db_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "db.sqlite"
            _write_db(db)
            self.assertEqual(read_public_key_from_db(db), "PK-DEFAULT")
            self.assertIsNone(read_public_key_from_db(db, "nobody"))

    def test_wait_for_download_loot_hit_and_timeout(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "db.sqlite"
            _write_db(db)
            row = wait_for_download_loot(db, 42, timeout=1.0, poll=0.05)
            self.assertEqual(row["size_bytes"], 524288)
            self.assertTrue(str(row["storage_path"]).endswith("a.bin"))
            with self.assertRaises(ScenarioFailed):
                wait_for_download_loot(db, 7, timeout=0.2, poll=0.05)


class LogParsingTests(unittest.TestCase):
    def test_public_key_from_json_logs(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            log = base / "master-kcp-20261122-120000-1.00.log"
            log.write_text(
                _json_line("listener started") + "\n"
                + _json_line("ECDH listener keypair ready", public_key="PK-LOG", listener="default")
                + "\n",
                encoding="utf-8",
            )
            self.assertEqual(
                read_public_key_from_logs(base, "master-kcp", since=0.0), "PK-LOG"
            )
            self.assertIsNone(read_public_key_from_logs(base, "other-prefix", since=0.0))

    def test_malformed_lines_are_skipped(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            (base / "p-1.log").write_text(
                "not json\n" + _json_line("ECDH listener keypair ready") + "\n",
                encoding="utf-8",
            )
            self.assertIsNone(read_public_key_from_logs(base, "p-", since=0.0))

    def test_count_2515_accepts_int_and_str_channel(self):
        lines = [
            _json_line("kcp lane message dispatched", channel=2515, bytes=100),
            _json_line("kcp lane message dispatched", channel="2515", bytes=50),
            _json_line("kcp lane message dispatched", channel=2590, bytes=999),
            _json_line("kcp lane session established"),
            "garbage",
        ]
        self.assertEqual(count_kcp_2515(lines), (2, 150))
        self.assertEqual(count_kcp_2515([]), (0, 0))

    def test_anomaly_strings_raise(self):
        assert_no_kcp_anomalies([_json_line("kcp lane message dispatched", channel=2515)])
        for needle in ("no data plane; message dropped", "channel table mismatch"):
            with self.assertRaises(ScenarioFailed):
                assert_no_kcp_anomalies([_json_line("boom: " + needle)])


class CdpRunnerTests(unittest.TestCase):
    def test_resolve_cdp_runner_prefers_python_helper(self):
        runner = resolve_cdp_runner()
        self.assertIsNotNone(runner)
        exe, script = runner
        self.assertEqual(exe, sys.executable)
        self.assertEqual(script.name, "invoke_cdp.py")
        self.assertTrue(script.is_file())

    def test_python_cdp_helper_rejects_missing_required_env(self):
        exe, script = resolve_cdp_runner()
        with self.assertRaises(ScenarioFailed) as ctx:
            invoke_cdp_helper(
                exe,
                script,
                agent_id="",
                remote_path="",
                payload_b64="",
                cdp_port=9333,
                mode="start",
                timeout=10.0,
            )
        self.assertIn("SMARTLINK_AGENT_ID", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()