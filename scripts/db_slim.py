#!/usr/bin/env python3
"""SmartLink 数据库瘦身工具（手动执行，默认只统计不动手）。

为什么需要它
------------
载荷产物（ts_payload_builds.artifact）和采集内容（ts_loot.data）以前直接以
BLOB 存进 SQLite。一次 30 MB 的载荷构建、一张 4 MB 的截图，都会原样写进库
文件；删掉记录后空间只会变成空闲页，文件不会自己缩小。结果就是
profiles/*.sqlite 动辄上百 MB，备份和打开都变慢。

脚本做四件事
------------
1. 把库里还留着的 BLOB 抽到磁盘（载荷进 profiles/artifacts/<库名>/，
   采集进 profiles/loot/），库里只留路径与 SHA-256。
2. status = done 的载荷构建只保留最近 20 条、且总字节不超过 256 MiB，
   更旧的连磁盘文件一起删；同内容重复产物只留一份文件。
3. status = stale 的构建只删文件、保留记录行（界面还要解释为什么失效）。
4. 最后 VACUUM，把空闲页真正还给磁盘。

用法
----
    python scripts/db_slim.py            # 只统计，不改任何文件
    python scripts/db_slim.py --apply    # 每个库先 VACUUM INTO 备份，再执行
    python scripts/db_slim.py --verify    # 核对「库里的记录」与「目录里的文件」

执行前请关闭 SmartLink.exe：VACUUM 需要独占写锁，程序开着会直接失败。
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import sqlite3
import sys
import time
from pathlib import Path

# 仓库根目录（scripts/ 的上一级）。
ROOT = Path(__file__).resolve().parent.parent
# 所有 profile 数据库都放在这里。
PROFILES_DIR = ROOT / "profiles"
# 载荷产物落盘根目录；实际文件在 <根>/<库名>/ 下，与 Rust 侧
# Database::artifacts_dir 的「一个库一个子目录」保持一致。
ARTIFACTS_ROOT = PROFILES_DIR / "artifacts"
# 采集内容落盘目录，与 Rust 侧 Database::loot_dir 保持一致。
LOOT_DIR = PROFILES_DIR / "loot"

# 采集内容一律落盘，不再按大小阈值分流。
# 与 app/src/core/dispatch/payload.rs 的 PAYLOAD_ARTIFACT_KEEP 保持一致。
PAYLOAD_ARTIFACT_KEEP = 20
# 单个库 done 产物的总字节上限（256 MiB），与 Rust 侧 PAYLOAD_ARTIFACT_MAX_BYTES 一致。
# 只限份数不管体积时，20 个 20 MB 的 Specter 产物就是 400 MB，所以再加一道字节闸。
PAYLOAD_ARTIFACT_MAX_BYTES = 256 * 1024 * 1024

# SHA-256 只用于核对文件内容，不参与路径推导。
HEX_DIGEST_LEN = 16


def human(num_bytes: float) -> str:
    """把字节数换成人类可读的 MB / KB。"""
    if num_bytes >= 1024 * 1024:
        return f"{num_bytes / 1024 / 1024:.1f} MB"
    if num_bytes >= 1024:
        return f"{num_bytes / 1024:.1f} KB"
    return f"{int(num_bytes)} B"


def connect_readonly(path: Path) -> sqlite3.Connection:
    """只读连接：dry-run 绝不产生写锁。"""
    uri = f"file:{path.as_posix()}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=10)
    conn.row_factory = sqlite3.Row
    return conn


def connect_readwrite(path: Path) -> sqlite3.Connection:
    """读写连接；调用方负责关库。"""
    uri = f"file:{path.as_posix()}?mode=rw"
    conn = sqlite3.connect(uri, uri=True, timeout=10)
    conn.row_factory = sqlite3.Row
    conn.execute("PRAGMA busy_timeout = 5000")
    return conn


def table_exists(conn: sqlite3.Connection, table: str) -> bool:
    row = conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)
    ).fetchone()
    return row is not None


def columns(conn: sqlite3.Connection, table: str) -> set[str]:
    """返回表的列名集合；表不存在时返回空集合。"""
    if not table_exists(conn, table):
        return set()
    return {row[1] for row in conn.execute(f"PRAGMA table_info({table})")}


def summarize(conn: sqlite3.Connection, path: Path) -> dict:
    """统计一个库里「可回收」的字节构成。"""
    payload_cols = columns(conn, "ts_payload_builds")
    loot_cols = columns(conn, "ts_loot")

    payload_rows = 0
    payload_bytes = 0
    if "artifact" in payload_cols:
        row = conn.execute(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(artifact)), 0) "
            "FROM ts_payload_builds WHERE artifact IS NOT NULL"
        ).fetchone()
        payload_rows, payload_bytes = int(row[0]), int(row[1])

    loot_rows = 0
    loot_bytes = 0
    loot_spillable = 0
    if "data" in loot_cols:
        # 有 data、又没有 storage_path 的行都要搬盘，历史小文件也不例外。
        row = conn.execute(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(data)), 0), "
            "COALESCE(SUM(CASE WHEN storage_path IS NULL OR storage_path = '' "
            "THEN LENGTH(data) ELSE 0 END), 0) "
            "FROM ts_loot WHERE data IS NOT NULL"
        ).fetchone()
        loot_rows, loot_bytes, loot_spillable = int(row[0]), int(row[1]), int(row[2])

    freelist = int(conn.execute("PRAGMA freelist_count").fetchone()[0])
    page_count = int(conn.execute("PRAGMA page_count").fetchone()[0])
    page_size = int(conn.execute("PRAGMA page_size").fetchone()[0])
    freelist_bytes = freelist * page_size

    return {
        "path": path,
        "file_bytes": path.stat().st_size,
        "payload_rows": payload_rows,
        "payload_bytes": payload_bytes,
        "loot_rows": loot_rows,
        "loot_bytes": loot_bytes,
        "loot_spillable": loot_spillable,
        "freelist_bytes": freelist_bytes,
        "page_count": page_count,
        "freelist": freelist,
        # 抽 BLOB + VACUUM 之后大致能缩到的体积。
        "reclaimable": payload_bytes + loot_spillable + freelist_bytes,
    }


def print_summary(info: dict) -> None:
    print(
        f"  {info['path'].name:<24} {human(info['file_bytes']):>9}"
        f"  载荷BLOB {human(info['payload_bytes']):>9}/{info['payload_rows']} 条"
        f"  采集BLOB {human(info['loot_bytes']):>9}/{info['loot_rows']} 条"
        f"  空闲页 {human(info['freelist_bytes']):>8}"
        f"  可回收约 {human(info['reclaimable'])}"
    )


def ensure_columns(conn: sqlite3.Connection) -> None:
    """给旧库补上新增列；已经有就跳过。"""
    payload_cols = columns(conn, "ts_payload_builds")
    if payload_cols:
        if "artifact_path" not in payload_cols:
            conn.execute("ALTER TABLE ts_payload_builds ADD COLUMN artifact_path TEXT")
        if "artifact_sha256" not in payload_cols:
            conn.execute("ALTER TABLE ts_payload_builds ADD COLUMN artifact_sha256 TEXT")
    loot_cols = columns(conn, "ts_loot")
    if loot_cols and "storage_path" not in loot_cols:
        conn.execute("ALTER TABLE ts_loot ADD COLUMN storage_path TEXT")
    conn.commit()


def artifacts_dir_for(db_name: str) -> Path:
    """返回某个库专属的产物目录：库与目录 1:1，避免互相删到对方的文件。"""
    return ARTIFACTS_ROOT / db_name


def safe_name(value: str) -> str:
    """把构建 id 压成安全的文件名片段，不允许路径分隔符。"""
    cleaned = re.sub(r"[^A-Za-z0-9._-]", "_", value)
    return cleaned or "build"


def extension_for(name: str, fmt: str) -> str:
    """按展示文件名取扩展名；没有就用 format 兜底。与 Rust 侧规则一致。"""
    if name:
        suffix = Path(name).suffix
        if re.fullmatch(r"\.[A-Za-z0-9]{1,10}", suffix):
            return suffix
    if fmt and re.fullmatch(r"[A-Za-z0-9]{1,10}", fmt):
        return f".{fmt}"
    return ""


def write_atomic(destination: Path, data: bytes) -> None:
    """先写临时文件再改名，避免 Ctrl+C 留下半截文件。"""
    destination.parent.mkdir(parents=True, exist_ok=True)
    temp = destination.with_name(destination.name + ".tmp")
    temp.write_bytes(data)
    os.replace(temp, destination)


def backup_database(conn: sqlite3.Connection, path: Path) -> Path:
    """VACUUM INTO 生成一份紧凑备份；目标文件必须不存在。"""
    stamp = time.strftime("%Y%m%d%H%M%S")
    destination = path.with_name(f"{path.name}.bak-{stamp}")
    literal = str(destination).replace("'", "''")
    conn.execute(f"VACUUM INTO '{literal}'")
    return destination


def extract_payload_artifacts(conn: sqlite3.Connection, db_name: str) -> tuple[int, int]:
    """把载荷 BLOB 写进本库专属目录并置空。返回 (抽取条数, 释放字节)。"""
    cols = columns(conn, "ts_payload_builds")
    if "artifact" not in cols:
        return 0, 0
    rows = conn.execute(
        "SELECT id, name, format, status, artifact FROM ts_payload_builds "
        "WHERE artifact IS NOT NULL"
    ).fetchall()
    extracted = 0
    freed = 0
    # 本库已落盘的摘要 -> 路径：同内容只写一份，其余行指向同一个文件。
    stored: dict[str, str] = {}
    for row in rows:
        build_id = str(row["id"])
        blob = row["artifact"]
        freed += len(blob)
        if row["status"] == "stale":
            # 失效产物没有再保存的价值，直接丢弃 BLOB，行保留。
            conn.execute(
                "UPDATE ts_payload_builds SET artifact = NULL WHERE id = ?", (build_id,)
            )
            continue
        digest = hashlib.sha256(blob).hexdigest()
        reused = stored.get(digest)
        if reused and Path(reused).is_file():
            destination = Path(reused)
        else:
            destination = artifacts_dir_for(db_name) / (
                safe_name(build_id) + extension_for(row["name"], row["format"])
            )
            write_atomic(destination, blob)
            stored[digest] = str(destination)
        conn.execute(
            "UPDATE ts_payload_builds "
            "SET artifact = NULL, artifact_path = ?, artifact_sha256 = ? WHERE id = ?",
            (str(destination), digest, build_id),
        )
        extracted += 1
    conn.commit()
    return extracted, freed


def extract_loot(conn: sqlite3.Connection) -> tuple[int, int]:
    """把全部采集内容写盘并置空。返回 (抽取条数, 释放字节)。"""
    cols = columns(conn, "ts_loot")
    if "data" not in cols:
        return 0, 0
    rows = conn.execute(
        "SELECT id, data FROM ts_loot "
        "WHERE data IS NOT NULL AND (storage_path IS NULL OR storage_path = '')"
    ).fetchall()
    extracted = 0
    freed = 0
    for row in rows:
        blob = row["data"]
        digest = hashlib.sha256(blob).hexdigest()[:HEX_DIGEST_LEN]
        destination = LOOT_DIR / f"{int(row['id'])}-{digest}.bin"
        write_atomic(destination, blob)
        conn.execute(
            "UPDATE ts_loot "
            "SET data = NULL, storage_path = ?, size_bytes = COALESCE(size_bytes, ?) "
            "WHERE id = ?",
            (str(destination), len(blob), int(row["id"])),
        )
        extracted += 1
        freed += len(blob)
    conn.commit()
    return extracted, freed


def prune_payload_builds(conn: sqlite3.Connection) -> tuple[int, int]:
    """done 只留最近 N 条且总量不超上限；stale 只删文件。返回 (删行数, 删文件数)。"""
    cols = columns(conn, "ts_payload_builds")
    if not cols:
        return 0, 0

    deleted_rows = 0
    deleted_files = 0

    # done：按创建时间倒序，份数与总字节都还有余量才保留；同一路径只计一次体积，
    # 否则去重后多条记录指向同一文件会把预算重复扣掉。
    rows = conn.execute(
        "SELECT id, artifact_path, COALESCE(size_bytes, 0) AS size_bytes FROM ts_payload_builds "
        "WHERE status = 'done' ORDER BY created_at DESC, id DESC"
    ).fetchall()
    expired: list[sqlite3.Row] = []
    kept_paths: set[str] = set()
    kept_rows = 0
    kept_bytes = 0
    for row in rows:
        path = row["artifact_path"]
        if path and path not in kept_paths:
            kept_paths.add(path)
            unique_cost = max(int(row["size_bytes"] or 0), 0)
        else:
            unique_cost = 0
        if kept_rows < PAYLOAD_ARTIFACT_KEEP and kept_bytes + unique_cost <= PAYLOAD_ARTIFACT_MAX_BYTES:
            kept_rows += 1
            kept_bytes += unique_cost
        else:
            expired.append(row)

    for row in expired:
        conn.execute("DELETE FROM ts_payload_builds WHERE id = ?", (row["id"],))
        deleted_rows += 1
        path = row["artifact_path"]
        if not path:
            continue
        # 删行后再看引用：别的构建行还在指同一个文件时只删行，不动文件。
        remaining = conn.execute(
            "SELECT COUNT(*) FROM ts_payload_builds WHERE artifact_path = ?", (path,)
        ).fetchone()[0]
        if remaining == 0:
            deleted_files += remove_file(path)

    # stale：文件删掉，记录行保留，路径与 BLOB 置空。
    stale_rows = conn.execute(
        "SELECT id, artifact_path FROM ts_payload_builds "
        "WHERE status = 'stale' AND artifact_path IS NOT NULL"
    ).fetchall()
    for row in stale_rows:
        conn.execute(
            "UPDATE ts_payload_builds "
            "SET artifact = NULL, artifact_path = NULL WHERE id = ?",
            (row["id"],),
        )
        remaining = conn.execute(
            "SELECT COUNT(*) FROM ts_payload_builds WHERE artifact_path = ?",
            (row["artifact_path"],),
        ).fetchone()[0]
        if remaining == 0:
            deleted_files += remove_file(row["artifact_path"])

    conn.commit()
    return deleted_rows, deleted_files


def remove_file(path: str) -> int:
    """删除磁盘文件；不存在也算成功。返回真正删掉的文件数。"""
    try:
        Path(path).unlink()
        return 1
    except FileNotFoundError:
        return 0
    except OSError as error:
        print(f"    ! 删除文件失败 {path}: {error}")
        return 0


def verify_database(path: Path) -> dict:
    """核对一个库：记录数、可下载数、文件在不在、有没有孤儿文件。

    只读连接，不改库也不动文件。返回的字典供 main 汇总。
    """
    result = {
        "name": path.name,
        "rows": 0,
        "done": 0,
        "with_path": 0,
        "present": 0,
        "missing": [],
        "size_bad": [],
        "inline": 0,
        "orphans": [],
        "dir_bytes": 0,
    }
    conn = connect_readonly(path)
    try:
        cols = columns(conn, "ts_payload_builds")
        if not cols:
            return result
        result["rows"] = int(conn.execute("SELECT COUNT(*) FROM ts_payload_builds").fetchone()[0])
        result["done"] = int(
            conn.execute("SELECT COUNT(*) FROM ts_payload_builds WHERE status = 'done'").fetchone()[0]
        )
        if "artifact" in cols:
            result["inline"] = int(
                conn.execute(
                    "SELECT COUNT(*) FROM ts_payload_builds WHERE artifact IS NOT NULL"
                ).fetchone()[0]
            )
        if "artifact_path" not in cols:
            return result
        rows = conn.execute(
            "SELECT id, artifact_path, size_bytes FROM ts_payload_builds "
            "WHERE artifact_path IS NOT NULL AND artifact_path <> ''"
        ).fetchall()
    finally:
        conn.close()

    result["with_path"] = len(rows)
    referenced = set()
    for row in rows:
        file_path = Path(row["artifact_path"])
        # Windows 路径大小写不敏感，统一小写比较，防止同一个文件被当成孤儿。
        referenced.add(str(file_path).lower())
        if not file_path.is_file():
            result["missing"].append(row["artifact_path"])
            continue
        result["present"] += 1
        size = row["size_bytes"]
        if size is not None and file_path.stat().st_size != int(size):
            result["size_bad"].append(row["artifact_path"])

    directory = artifacts_dir_for(path.stem)
    if directory.is_dir():
        for item in directory.iterdir():
            if not item.is_file():
                continue
            result["dir_bytes"] += item.stat().st_size
            if str(item).lower() not in referenced:
                result["orphans"].append(item.name)
    return result


def print_verify(result: dict) -> None:
    print(
        f"  {result['name']:<22} 记录 {result['rows']:>3} / done {result['done']:>3}"
        f" / 有路径 {result['with_path']:>3} / 文件在 {result['present']:>3}"
        f" / 缺失 {len(result['missing']):>2} / 大小不符 {len(result['size_bad']):>2}"
        f" / 孤儿 {len(result['orphans']):>2} / 内联BLOB {result['inline']:>2}"
        f" / 目录 {human(result['dir_bytes'])}"
    )
    for name in result["missing"][:5]:
        print(f"      ! 缺失: {name}")
    for name in result["size_bad"][:5]:
        print(f"      ! 大小不符: {name}")
    for name in result["orphans"][:5]:
        print(f"      ! 孤儿: {name}")


def apply_database(path: Path) -> None:
    """对一个库执行完整瘦身流程。"""
    before = path.stat().st_size
    conn = connect_readwrite(path)
    try:
        ensure_columns(conn)
        backup = backup_database(conn, path)
        print(f"  备份 -> {backup.name} ({human(backup.stat().st_size)})")

        extracted, payload_freed = extract_payload_artifacts(conn, path.stem)
        print(f"  载荷 BLOB 出库 {extracted} 条，{human(payload_freed)}")
        loot_extracted, loot_freed = extract_loot(conn)
        print(f"  采集 BLOB 出库 {loot_extracted} 条，{human(loot_freed)}")
        rows, files = prune_payload_builds(conn)
        print(f"  清理过期构建 {rows} 行、文件 {files} 个")

        conn.execute("VACUUM")
        conn.commit()
    finally:
        conn.close()

    after = path.stat().st_size
    saved = before - after
    print(f"  完成：{human(before)} -> {human(after)}，缩小 {human(max(saved, 0))}")


def main() -> int:
    parser = argparse.ArgumentParser(description="SmartLink 数据库瘦身（默认只统计）")
    parser.add_argument(
        "--apply",
        action="store_true",
        help="实际执行：备份、抽 BLOB 落盘、清理过期构建、VACUUM",
    )
    parser.add_argument(
        "--verify",
        action="store_true",
        help="只核对库记录与产物目录是否一致（记录数 / 缺失 / 孤儿）",
    )
    args = parser.parse_args()

    if not PROFILES_DIR.is_dir():
        print(f"找不到 profile 目录：{PROFILES_DIR}")
        return 1

    databases = sorted(PROFILES_DIR.glob("*.sqlite"))
    if not databases:
        print(f"{PROFILES_DIR} 下没有 .sqlite 文件")
        return 0

    if args.verify:
        print(f"核对模式（只读）：{len(databases)} 个数据库")
        total_rows = total_path = total_present = total_missing = total_orphans = 0
        for path in databases:
            try:
                result = verify_database(path)
            except sqlite3.Error as error:
                print(f"  {path.name}: 读取失败：{error}")
                continue
            print_verify(result)
            total_rows += result["rows"]
            total_path += result["with_path"]
            total_present += result["present"]
            total_missing += len(result["missing"])
            total_orphans += len(result["orphans"])
        print(
            f"合计：记录 {total_rows} 条 / 有路径 {total_path} 条"
            f" / 文件在 {total_present} 个 / 缺失 {total_missing} 个 / 孤儿 {total_orphans} 个"
        )
        return 0

    print(f"{'执行模式' if args.apply else '统计模式（不改文件）'}：{len(databases)} 个数据库")
    total_file = 0
    total_reclaimable = 0
    for path in databases:
        conn = connect_readonly(path) if not args.apply else None
        try:
            if conn is None:
                conn = connect_readwrite(path)
            info = summarize(conn, path)
            print_summary(info)
            total_file += info["file_bytes"]
            total_reclaimable += info["reclaimable"]
        except sqlite3.Error as error:
            print(f"  {path.name}: 读取失败：{error}")
        finally:
            if conn is not None:
                conn.close()
    print(f"合计 {human(total_file)}，预计可回收约 {human(total_reclaimable)}")

    if not args.apply:
        print("\n以上只是统计。确认后执行：python scripts/db_slim.py --apply")
        return 0

    print("\n开始执行（每个库都会先备份）：")
    for path in databases:
        print(f"\n[{path.name}]")
        try:
            apply_database(path)
        except sqlite3.Error as error:
            print(f"  失败：{error}（请确认 SmartLink.exe 已关闭）")
    return 0


if __name__ == "__main__":
    sys.exit(main())