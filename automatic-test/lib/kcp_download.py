"""
lib/kcp_download.py — 场景 35 的纯逻辑：CDP 触发、日志与数据库核对。

场景 35 要证明的不是“接口返回 200”，而是“ECDH 会话建立后，下载字节真的
走 KCP 2515 通道，最终落盘且哈希一致”。因此本模块只做可单测的事情：
调 node 脚本下发 Tauri 命令、从 JSON 日志里取 ECDH 公钥、统计 2515 派发
条数与字节数、扫 KCP 异常串、查 loot / transfer 终态。进程拉起、数据库
bootstrap 与断言编排留在场景里。

依赖只有标准库，不导入 test.py，避免单测反向拖入整个 harness。
"""

from __future__ import annotations

import json
import os
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

from .app_boot import find_new_log_files
from .wait import ScenarioFailed

#: KCP 下载通道号（agent/specter/src/agent/kcp_channels.rs:11）。
KCP_CHANNEL = 2515

#: 下载分片派发日志的 message 字段（screen_udp_kcp_dispatch.rs:161）。
KCP_DISPATCH_MESSAGE = "kcp lane message dispatched"

#: listener 生成 ECDH 密钥对时打的 message 字段
#: （edge/src/listeners/http/mod.rs:214-221）。
ECDH_READY_MESSAGE = "ECDH listener keypair ready"

#: KCP 通道的四种异常串。任一出现都说明数据面出了问题，
#: 即使最终文件哈希对上了也不能算通过。
KCP_ANOMALY_STRINGS: tuple[str, ...] = (
    "no data plane; message dropped",
    "message rejected",
    "channel table mismatch",
    "handler failed",
)

#: 下载产物在 ts_loot 里的 kind 值（dispatch/filesystem/download.rs:493）。
_DOWNLOAD_LOOT_KIND = "download"

#: 单次日志扫描最多读这么多行；日志文件很小，设上限只为防止异常膨胀。
_LOG_MAX_LINES = 200_000

#: CDP 脚本允许的三种模式：只下发屏幕流、只下发下载、两者都做。
_VALID_MODES = ("start", "download", "both")

#: 优先使用的零依赖 Python CDP 脚本与 Node 回退脚本路径。
_PY_CDP_SCRIPT = Path(__file__).resolve().parent / "invoke_cdp.py"
_MJS_CDP_SCRIPT = Path(__file__).resolve().parent / "invoke_cdp.mjs"


def resolve_cdp_runner() -> tuple[str, Path] | None:
    """解析可用的 CDP 执行器与脚本路径。

    优先使用纯标准库 Python 实现（``invoke_cdp.py``），使场景 35/36/37 在无 Node.js
    的 Windows 靶机环境也能直接运行；缺失时回退到 ``node`` + ``invoke_cdp.mjs``。
    """
    if _PY_CDP_SCRIPT.is_file():
        return (sys.executable, _PY_CDP_SCRIPT)
    node_exe = shutil.which("node")
    if node_exe is not None and _MJS_CDP_SCRIPT.is_file():
        return (node_exe, _MJS_CDP_SCRIPT)
    return None


def invoke_cdp_helper(
    node_exe,
    script_path,
    *,
    agent_id: str,
    remote_path: str,
    payload_b64: str,
    cdp_port: int,
    mode: str,
    timeout: float,
) -> dict:
    """跑 node CDP 脚本，返回它打印的 JSON 结果。

    失败（非 0 退出、超时、stdout 没有 JSON）一律抛 ScenarioFailed，并把
    stderr 尾部带出来：CDP 的报错都在浏览器侧，不带上就只能看到“命令失败”。
    """
    if mode not in _VALID_MODES:
        raise ScenarioFailed(f"未知的 CDP 模式 {mode!r}，只支持 {_VALID_MODES}")
    env = dict(os.environ)
    env.update(
        {
            "SMARTLINK_AGENT_ID": str(agent_id),
            "SMARTLINK_REMOTE_PATH": str(remote_path),
            "SMARTLINK_SCREEN_PAYLOAD": str(payload_b64),
            "SMARTLINK_CDP_PORT": str(int(cdp_port)),
            "SMARTLINK_CDP_MODE": mode,
        }
    )
    try:
        completed = subprocess.run(
            [str(node_exe), str(script_path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env=env,
        )
    except subprocess.TimeoutExpired as exc:
        raise ScenarioFailed(f"CDP 脚本 {timeout:.1f}s 未结束（模式 {mode}）") from exc
    if completed.returncode != 0:
        stderr = (completed.stderr or "").strip()[-800:]
        stdout = (completed.stdout or "").strip()[-400:]
        raise ScenarioFailed(
            f"CDP 脚本退出码 {completed.returncode}（模式 {mode}）："
            f"stderr={stderr!r} stdout={stdout!r}"
        )
    # node 可能先打警告行，因此从后往前找第一条合法 JSON 对象。
    for line in reversed((completed.stdout or "").splitlines()):
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            parsed = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(parsed, dict):
            return parsed
    raise ScenarioFailed(
        f"CDP 脚本没有输出 JSON（模式 {mode}）：{(completed.stdout or '').strip()[-400:]!r}"
    )


def read_public_key_from_logs(
    log_dir,
    prefix: str,
    since: float,
    *,
    timeout: float = 0.0,
    interval: float = 0.2,
) -> str | None:
    """从本次运行的 JSON 日志里取 listener ECDH 公钥。

    只认 ``fields.message == "ECDH listener keypair ready"`` 的行，公钥在
    ``fields.public_key``。默认单次扫描（timeout=0）；传正数则轮询到超时。
    返回 None 表示没找到，由调用方决定是回退数据库还是直接失败。
    """
    deadline = time.monotonic() + max(0.0, float(timeout))
    while True:
        for path in find_new_log_files(log_dir, prefix, since):
            try:
                lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
            except OSError:
                # 轮转或写入中的短暂不可读，下一轮再试。
                continue
            for line in lines[:_LOG_MAX_LINES]:
                record = _parse_record(line)
                if record is None:
                    continue
                fields = record.get("fields")
                if not isinstance(fields, dict):
                    continue
                if fields.get("message") != ECDH_READY_MESSAGE:
                    continue
                public_key = fields.get("public_key")
                if isinstance(public_key, str) and public_key:
                    return public_key
        if time.monotonic() >= deadline:
            return None
        time.sleep(interval)


def read_public_key_from_db(db_path, listener_name: str = "default") -> str | None:
    """只读查 ``ts_listener_keypairs``，作为日志缺失时的回退路径。"""
    connection = _connect_readonly(db_path)
    if connection is None:
        return None
    try:
        row = connection.execute(
            "SELECT public_key FROM ts_listener_keypairs WHERE listener_name = ?",
            (listener_name,),
        ).fetchone()
    except sqlite3.Error:
        return None
    finally:
        connection.close()
    if not row or not row[0]:
        return None
    return str(row[0])


def read_latest_agent_id(db_path) -> int | None:
    """取当前最大的 ``agent_id``；没有行或读不到时返回 None。"""
    connection = _connect_readonly(db_path)
    if connection is None:
        return None
    try:
        row = connection.execute(
            "SELECT agent_id FROM ts_agents ORDER BY agent_id DESC LIMIT 1"
        ).fetchone()
    except sqlite3.Error:
        return None
    finally:
        connection.close()
    if not row:
        return None
    try:
        return int(row[0])
    except (TypeError, ValueError):
        return None


def read_agent_ids_for_host(db_path, host: str) -> list[int]:
    """按回连地址列出某主机的全部 ``agent_id``（升序去重）；读不到返回空表。

    为什么需要它：一个 run 的数据库跨场景复用，本机回环 agent 的 ``agent_id``
    数值可能大于靶机 agent。按“最大 agent_id”取会把下载派给上一个场景的残留
    agent（2026-11-22 场景 36 实测 0x7AF530AD 抢占、真靶机 0x50D9E659 收不到
    FsDownload）。调用方再用“拉起前快照 + 新增行”确认本场景这次回连。
    """
    connection = _connect_readonly(db_path)
    if connection is None:
        return []
    try:
        rows = connection.execute(
            "SELECT DISTINCT agent_id FROM ts_agents "
            "WHERE external_ip = ? OR internal_ip = ? ORDER BY agent_id",
            (host, host),
        ).fetchall()
    except sqlite3.Error:
        return []
    finally:
        connection.close()
    ids: list[int] = []
    for row in rows:
        try:
            ids.append(int(row[0]))
        except (TypeError, ValueError):
            continue
    return ids


def new_agent_id_for_host(db_path, host: str, known: set[int]) -> int:
    """取本场景在 ``host`` 上新增的唯一 ``agent_id``；不唯一直接判失败。

    为什么不能退回"最大 agent_id"：同一 run 的数据库跨场景复用，本机回环
    agent 的数值可能更大，会把任务派给上一个场景的残留 agent，真 agent 收不到
    命令（2026-11-22 场景 35/37 实测 0xFDB52AF9 抢占）。
    """
    current = set(read_agent_ids_for_host(db_path, host))
    new_ids = current - known
    if len(new_ids) != 1:
        raise ScenarioFailed(
            f"主机 {host} 本场景新增 agent 行数={len(new_ids)}，期望 1；"
            f"拉起前={sorted(known)}，当前={sorted(current)}"
        )
    return next(iter(new_ids))


def count_kcp_2515(lines) -> tuple[int, int]:
    """统计 2515 通道的派发条数与载荷字节数。

    ``lines`` 可以是文件行（str）或已解析的 dict。channel 比较统一转成字符串，
    这样日志里写成数字 2515 还是字符串 "2515" 都能命中。
    """
    dispatch_count = 0
    total_bytes = 0
    for item in lines:
        record = item if isinstance(item, dict) else _parse_record(item)
        if record is None:
            continue
        fields = record.get("fields")
        if not isinstance(fields, dict):
            continue
        if fields.get("message") != KCP_DISPATCH_MESSAGE:
            continue
        if str(fields.get("channel")) != str(KCP_CHANNEL):
            continue
        dispatch_count += 1
        try:
            total_bytes += int(fields.get("bytes") or 0)
        except (TypeError, ValueError):
            # 字节字段坏了就按 0 计，条数仍然有效；异常串检查会兜住真问题。
            continue
    return dispatch_count, total_bytes


def assert_no_kcp_anomalies(lines) -> None:
    """命中任一 KCP 异常串就抛 ScenarioFailed，并带上原始行。"""
    for line in lines:
        text = line if isinstance(line, str) else json.dumps(line, ensure_ascii=False)
        for needle in KCP_ANOMALY_STRINGS:
            if needle in text:
                raise ScenarioFailed(f"KCP 通道异常 {needle!r}：{text[:240]}")


def wait_for_download_loot(
    db_path,
    agent_id: int,
    timeout: float,
    poll: float = 0.3,
) -> dict:
    """轮询 ``ts_loot``，直到出现该 agent 的 download 产物。"""
    deadline = time.monotonic() + float(timeout)
    while True:
        row = _query_download_loot(db_path, agent_id)
        if row is not None:
            return row
        if time.monotonic() >= deadline:
            raise ScenarioFailed(
                f"{timeout:.1f}s 内 ts_loot 没有 agent {agent_id} 的 download 产物"
            )
        time.sleep(poll)


def read_transfer_row(db_path, agent_id: int) -> dict | None:
    """读该 agent 最近一条传输记录；没有行或读不到时返回 None。"""
    connection = _connect_readonly(db_path)
    if connection is None:
        return None
    columns = (
        "id",
        "agent_id",
        "direction",
        "local_path",
        "remote_path",
        "size_bytes",
        "transferred_bytes",
        "status",
        "error",
        "task_id",
        "operator",
        "created_at",
        "finished_at",
    )
    try:
        row = connection.execute(
            f"SELECT {', '.join(columns)} FROM ts_transfers "
            "WHERE agent_id = ? ORDER BY id DESC LIMIT 1",
            (int(agent_id),),
        ).fetchone()
    except sqlite3.Error:
        return None
    finally:
        connection.close()
    if not row:
        return None
    return dict(zip(columns, row, strict=False))


def _query_download_loot(db_path, agent_id: int) -> dict | None:
    """单次查询 download 产物；schema 未就绪时按“还没到”处理。"""
    connection = _connect_readonly(db_path)
    if connection is None:
        return None
    try:
        row = connection.execute(
            "SELECT id, storage_path, size_bytes, file_path FROM ts_loot "
            "WHERE kind = ? AND agent_id = ? ORDER BY id DESC LIMIT 1",
            (_DOWNLOAD_LOOT_KIND, int(agent_id)),
        ).fetchone()
    except sqlite3.Error:
        return None
    finally:
        connection.close()
    if not row:
        return None
    return {
        "id": row[0],
        "storage_path": row[1],
        "size_bytes": row[2],
        "file_path": row[3],
    }


def _connect_readonly(db_path) -> sqlite3.Connection | None:
    """打开只读连接；库还没建好或打不开时返回 None。"""
    path = Path(db_path)
    if not path.is_file():
        return None
    try:
        uri = f"{path.resolve().as_uri()}?mode=ro"
        return sqlite3.connect(uri, uri=True)
    except (OSError, sqlite3.Error):
        return None


def _parse_record(line) -> dict | None:
    """把一行日志解析成 dict；非 JSON 行返回 None。"""
    if not isinstance(line, str):
        return None
    stripped = line.strip()
    if not stripped.startswith("{"):
        return None
    try:
        parsed = json.loads(stripped)
    except json.JSONDecodeError:
        return None
    return parsed if isinstance(parsed, dict) else None