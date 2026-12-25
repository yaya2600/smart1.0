"""
采集 SmartLink v2 场景失败现场，写入 ``test-results/`` 并同时打印。

v2 是单进程单二进制：没有 teamserver 进程，也没有 CLI 调试接口。
失败诊断的现场来源只剩三处 —— ``env.toml`` 配置快照、exe 同级
``logs/`` 进程日志、SQLite 数据库。因此本模块不再调用任何 HTTP/CLI。

``test.py`` 用它写：
``test-results/YYYY-MM-DD/run_<HHMMSS>_<uuid>/scenario_NN_failure.txt``
以及同一 run 目录下的 ``scenario_NN_diag/`` 诊断包。
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import traceback
import uuid
from collections import deque
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Protocol, runtime_checkable

# v2 已删除 CLI 快照接口。报告里保留同名段落并写明取证去向，
# 让排障者知道下一步该看日志还是查 SQLite，而不是面对空白段落。
_V2_AGENTS_HINT = (
    "v2 无 CLI agent 列表接口；查询 SQLite ts_agents 表，"
    "或在进程日志中检索 register / checkin 行。"
)
_V2_LISTENERS_HINT = (
    "v2 只保留 agent 回连口；监听地址与端口见 profile 配置和启动日志。"
)
_V2_REQUESTS_HINT = (
    "v2 无 listener 请求统计接口；在进程日志中检索 handshake / agent 关键字。"
)
_V2_AUDIT_HINT = (
    "v2 审计写入 SQLite audit_log 表；也可用下方日志时间线复核。"
)


@runtime_checkable
class DiagnosticContext(Protocol):
    """诊断采集所需的最小上下文形状。

    v2 是单进程单二进制，不再有 CLI 客户端（``ctx.cli`` 已随 P6d 4.2b 清退）。
    失败现场只依赖 ``env`` 里的配置快照；需要更多现场时从日志与 SQLite
    取证，或由后续黑盒场景的 ``RunContext.app`` 提供进程句柄。
    """

    # env.toml 解析结果，键名与配置文件保持一致。
    env: dict[str, Any]


def tail_text_file(path: Path, max_lines: int) -> str:
    """Return the last *max_lines* lines of *path* as a string (UTF-8, replace errors).

    Public for unit tests. Returns an explanatory message if the file cannot be read.
    """
    if max_lines <= 0:
        return ""
    try:
        with open(path, "rb") as fh:
            last = deque(fh, maxlen=max_lines)
    except OSError as exc:
        return f"(could not read log file {path}: {exc})"
    text = b"".join(last).decode("utf-8", errors="replace")
    # 统一换行符为 \n：Windows 文本文件用 CRLF，按原样返回会把 \r\n
    # 泄进日志片段与断言，跨平台比对时对不上。
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    if text and not text.endswith("\n"):
        text += "\n"
    return text


def capture_server_logs(ctx: DiagnosticContext, lines: int = 100) -> str:
    """Return the last *lines* of the SmartLink 进程日志。

    v2 的日志落在 exe 同级 ``logs/`` 目录，路径由 ``env["app"]["log_file"]``
    指定；``env["teamserver"]["log_file"]`` 只作为旧 profile 的兼容键读取。
    两者都没有时返回配置指引 —— v2 不再提供 CLI 日志接口。
    """
    app = ctx.env.get("app") or {}
    if not isinstance(app, dict):
        app = {}
    teamserver = ctx.env.get("teamserver") or {}
    if not isinstance(teamserver, dict):
        teamserver = {}

    log_file = app.get("log_file") or teamserver.get("log_file")
    if log_file:
        p = Path(str(log_file)).expanduser()
        if p.is_file():
            return tail_text_file(p, lines)
        return f"(log_file path does not exist or is not a file: {p})"

    return (
        "(no log file configured: set app.log_file in env.toml to the "
        "SmartLink 进程日志路径；v2 不再提供 CLI 日志接口)\n"
    )


def _safe_json_dump(data: Any) -> str:
    try:
        return json.dumps(data, indent=2, default=str, ensure_ascii=False)
    except (TypeError, ValueError) as exc:
        return f"(could not serialize: {exc})\n{data!r}"


def build_failure_diagnostic_report(
    ctx: DiagnosticContext,
    scenario_id: str,
    scenario_title: str,
    exc: BaseException,
    *,
    log_lines: int = 100,
    scenario_active_pass: str | None = None,
    scenario_stdout_tail: str | None = None,
    scenario_stderr_tail: str | None = None,
    harness_output_max_chars: int = 24_576,
) -> str:
    """Assemble the full diagnostic text written to the failure file and printed.

    *scenario_active_pass* — optional label from matrix scenarios (e.g. ``"demon"``,
    ``"specter"``) set on the harness ``RunContext`` while a pass runs.

    *scenario_stdout_tail* / *scenario_stderr_tail* — bounded tails of harness
    process streams while the scenario executed (typically the last
    *harness_output_max_chars* characters per stream).
    """
    ts = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    err_txt = "".join(traceback.format_exception(type(exc), exc, exc.__traceback__))

    def _cap_tail(text: str | None) -> str:
        if not text:
            return ""
        if len(text) <= harness_output_max_chars:
            return text
        return text[-harness_output_max_chars:]

    # v2 已删除 CLI 快照接口：代理列表、监听器、审计都改从日志与 SQLite
    # 取证。这里保留原有段落并写明去向，避免排障习惯断档。
    log_tail = capture_server_logs(ctx, lines=log_lines)
    agents_txt = _V2_AGENTS_HINT
    listeners_txt = _V2_LISTENERS_HINT
    request_diag = _V2_REQUESTS_HINT
    audit_txt = _V2_AUDIT_HINT

    parts = [
        "SmartLink v2 — scenario failure diagnostic",
        f"Scenario: {scenario_id} — {scenario_title}",
        f"Captured (UTC): {ts}",
        "",
    ]

    if scenario_active_pass:
        parts.extend(
            [
                "=== SCENARIO CONTEXT ===",
                f"Active agent pass: {scenario_active_pass}",
                "",
            ]
        )

    out_tail = _cap_tail(scenario_stdout_tail)
    if out_tail.strip():
        parts.extend(
            [
                "=== SCENARIO STDOUT TAIL (harness) ===",
                out_tail.rstrip("\n"),
                "",
            ]
        )

    err_harness_tail = _cap_tail(scenario_stderr_tail)
    if err_harness_tail.strip():
        parts.extend(
            [
                "=== SCENARIO STDERR TAIL (harness) ===",
                err_harness_tail.rstrip("\n"),
                "",
            ]
        )

    parts.extend(
        [
            "=== EXCEPTION ===",
            err_txt.rstrip("\n"),
            "",
            "=== APP LOG TAIL ===",
            log_tail.rstrip("\n"),
            "",
            "=== ACTIVE AGENTS ===",
            agents_txt,
            "",
            "=== LISTENERS ===",
            listeners_txt,
            "",
            "=== REQUEST DIAGNOSTICS ===",
            request_diag,
            "",
            "=== AUDIT TRAIL ===",
            audit_txt,
            "",
        ]
    )
    return "\n".join(parts) + "\n"


def _build_agent_state(ctx: DiagnosticContext) -> dict:
    """v2 占位代理快照。

    旧实现逐台调用 ``agent list`` / ``agent show`` / ``agent packet-ring``；
    v2 的 CLI 面已清退，代理注册状态统一以 SQLite ``ts_agents`` 表为准。
    保留同名产物与 ``agents`` 键，让既有排障脚本不必改读取路径。
    """
    return {
        "captured_at": datetime.now(timezone.utc).isoformat(),
        "note": _V2_AGENTS_HINT,
        "agents": [],
    }


def _build_app_state(ctx: DiagnosticContext) -> dict:
    """收集 v2 单进程现场：日志路径与日志尾部。

    v2 没有 teamserver 进程，配置快照来自 ``ctx.env``；这里只落盘
    日志定位信息与尾部内容，端口与代理状态由日志时间线复核。
    """
    env = ctx.env if isinstance(ctx.env, dict) else {}
    app = env.get("app") or {}
    if not isinstance(app, dict):
        app = {}
    return {
        "captured_at": datetime.now(timezone.utc).isoformat(),
        "process": "SmartLink.exe（单进程单二进制）",
        "log_file": app.get("log_file"),
        "server_log_tail": capture_server_logs(ctx, lines=200),
    }


def _build_timeline(
    audit_log: list[dict],
    server_log_tail: str,
    harness_stdout: str | None,
    harness_stderr: str | None,
) -> str:
    """Merge audit log, server log lines, and harness output into a readable timeline.

    Items that carry a timestamp are sorted chronologically.  Harness output is
    appended at the end (it carries no per-line timestamps).
    """
    lines: list[tuple[str, str]] = []  # (iso-ish timestamp, text)

    for entry in audit_log:
        ts = str(entry.get("ts") or entry.get("timestamp") or "")
        parts = []
        for key in ("action", "operator", "agent_id", "detail", "result_status"):
            val = entry.get(key)
            if val:
                parts.append(f"{key}={val}")
        text = "  ".join(parts) if parts else str(entry)
        lines.append((ts, f"[AUDIT] {text}"))

    for raw_line in server_log_tail.splitlines():
        # Server log lines look like "2026-04-30T10:43:57Z  <text>" or "<text>".
        stripped = raw_line.strip()
        if not stripped:
            continue
        parts_split = stripped.split(None, 1)
        if len(parts_split) == 2 and "T" in parts_split[0] and ":" in parts_split[0]:
            ts, text = parts_split
        else:
            ts, text = "", stripped
        lines.append((ts, f"[SERVER] {text}"))

    # Sort by timestamp; empty timestamps sort last so they appear at the top
    # of the "no timestamp" group rather than pushing out timestamped entries.
    lines.sort(key=lambda t: (t[0] == "", t[0]))

    result_parts = ["=== TIMELINE (audit + server log, chronological) ===", ""]
    for _ts, text in lines:
        prefix = f"{_ts}  " if _ts else "                     "
        result_parts.append(f"{prefix}{text}")

    if harness_stdout and harness_stdout.strip():
        result_parts.extend(["", "=== HARNESS STDOUT (at failure) ===", harness_stdout.rstrip()])

    if harness_stderr and harness_stderr.strip():
        result_parts.extend(["", "=== HARNESS STDERR (at failure) ===", harness_stderr.rstrip()])

    result_parts.append("")
    return "\n".join(result_parts)


def write_scenario_diag_bundle(
    run_dir: Path,
    scenario_id: str,
    ctx: DiagnosticContext,
    *,
    harness_stdout: str | None = None,
    harness_stderr: str | None = None,
) -> Path:
    """Write a per-scenario diagnostic bundle to ``<run_dir>/scenario_<id>_diag/``.

    四个产物：

    * ``agent_state.json``  — v2 占位快照（代理状态以 SQLite 为准）
    * ``app_state.json``    — 单进程日志路径与日志尾部
    * ``timeline.txt``      — 日志时间线 + harness 输出
    * ``last_packets.bin``  — v2 无 packet-ring 接口，固定写空文件占位

    本函数不做网络请求，也不调用任何 CLI；写盘失败会直接上抛，
    由上层转成非 0 退出码，避免空诊断包被当成成功。
    """
    diag_dir = run_dir / f"scenario_{scenario_id}_diag"
    diag_dir.mkdir(parents=True, exist_ok=True)

    # ── agent_state.json：占位说明，保留 agents 键供既有脚本读取 ────────────
    agent_state = _build_agent_state(ctx)
    (diag_dir / "agent_state.json").write_text(
        _safe_json_dump(agent_state), encoding="utf-8"
    )

    # ── app_state.json：v2 现场只剩进程日志 ──────────────────────────────────
    app_state = _build_app_state(ctx)
    (diag_dir / "app_state.json").write_text(
        _safe_json_dump(app_state), encoding="utf-8"
    )

    # ── timeline.txt：v2 无审计接口，审计列表传空，只排日志与 harness ────────
    server_log_tail = app_state.get("server_log_tail") or ""
    timeline = _build_timeline([], server_log_tail, harness_stdout, harness_stderr)
    (diag_dir / "timeline.txt").write_text(timeline, encoding="utf-8")

    # ── last_packets.bin：无 packet-ring 接口，固定空文件保持产物齐全 ────────
    (diag_dir / "last_packets.bin").write_bytes(b"")

    return diag_dir.resolve()


def _remove_latest_entry(latest: Path) -> None:
    """删除旧的 ``latest`` 条目；兼容符号链接、Windows 目录联接与普通文件。"""
    if not latest.exists() and not latest.is_symlink():
        return
    if latest.is_symlink():
        latest.unlink(missing_ok=True)
        return
    if getattr(latest, "is_junction", lambda: False)():
        # 目录联接不是普通目录，rmdir 只移除联接本身，不删目标目录内容。
        try:
            latest.rmdir()
        except OSError:
            latest.unlink(missing_ok=True)
        return
    if latest.is_dir():
        shutil.rmtree(latest, ignore_errors=True)
    else:
        latest.unlink(missing_ok=True)


def _refresh_latest_symlink(latest: Path, run_dir: Path) -> None:
    """把 ``latest`` 指向 *run_dir*，覆盖上一次运行的指向。

    Windows 上 ``os.replace`` 无法覆盖一个已存在的符号链接（会抛
    ``OSError``），必须先把旧链接删掉。普通用户默认没有
    ``SeCreateSymbolicLinkPrivilege``，``os.symlink`` 会报 WinError 1314；
    此时改用不需要管理员权限的目录联接（``mklink /J``），再不行才退化为
    记录目标路径的普通文本指针文件，保证未提权环境也能正常跑场景。
    """
    tmp = latest.with_name(latest.name + ".tmp")
    tmp.unlink(missing_ok=True)
    _remove_latest_entry(latest)
    target = run_dir.resolve()
    try:
        os.symlink(target, latest)
        return
    except OSError:
        pass
    if sys.platform == "win32":
        try:
            completed = subprocess.run(
                ["cmd", "/c", "mklink", "/J", str(latest), str(target)],
                capture_output=True,
                timeout=10,
                check=False,
            )
            if completed.returncode == 0 and latest.exists():
                return
        except (OSError, subprocess.TimeoutExpired):
            pass
    latest.write_text(str(target), encoding="utf-8")

def create_run_dir(automatic_test_root: Path) -> Path:
    """Create and return a per-run subfolder under ``test-results/<date>/``.

    The folder name is ``run_<HHMMSS>_<short-uuid>`` so multiple runs on the
    same day never collide.  A ``test-results/latest`` symlink is updated to
    point at the new directory.
    """
    now = datetime.now(timezone.utc)
    day = now.strftime("%Y-%m-%d")
    tag = now.strftime("%H%M%S") + "_" + uuid.uuid4().hex[:8]
    run_dir = automatic_test_root / "test-results" / day / f"run_{tag}"
    run_dir.mkdir(parents=True, exist_ok=True)

    latest = automatic_test_root / "test-results" / "latest"
    _refresh_latest_symlink(latest, run_dir)

    return run_dir


def write_scenario_failure_file(
    run_dir: Path,
    scenario_id: str,
    text: str,
) -> Path:
    """Write *text* under ``<run_dir>/scenario_<id>_failure.txt``."""
    run_dir.mkdir(parents=True, exist_ok=True)
    path = run_dir / f"scenario_{scenario_id}_failure.txt"
    path.write_text(text, encoding="utf-8")
    # 直接返回 path 而非 path.resolve()：Windows 上 resolve() 会把
    # ADMINI~1 这类 8.3 短名展开，导致返回值的父目录与调用方传入的
    # run_dir 不一致，路径拼接和断言都会错位。
    return path

def write_run_summary(
    run_dir: Path,
    *,
    finished_at: str,
    passed: int,
    failed: int,
    skipped: int,
    total: int,
    windows_wfp_degraded: bool,
    scenarios: list[dict[str, object]],
) -> Path:
    """写 run_summary.json 并做落盘断言。
    历史问题：run_120510 整轮通过却留下空 run 目录，旧收尾段在
    try/except OSError 里静默写摘要，写盘失败被吞掉且 main() 可能在
    写摘要前异常退出。此处抽成独立函数，写后强制断言文件已落盘、JSON
    可解析、scenarios 字段为列表——任一项不满足就抛 AssertionError，
    让上层退出码非 0，避免空目录误判通过。
    """
    run_dir.mkdir(parents=True, exist_ok=True)
    path = run_dir / 'run_summary.json'
    summary = {
        "finished_at": finished_at,
        "passed": passed,
        "failed": failed,
        "skipped": skipped,
        "total": total,
        "windows_wfp_degraded": windows_wfp_degraded,
        "scenarios": scenarios,
    }
    # 写入即断言：OSError（磁盘满/权限）必须上抛，不能再静默吞掉。
    path.write_text(
        json.dumps(summary, ensure_ascii=False, indent=2) + chr(10),
        encoding='utf-8',
    )
    # 落盘断言：文件必须存在，否则空目录会被误判为“通过”。
    assert path.is_file(), f'run_summary.json 未落盘: {path}'
    reloaded = json.loads(path.read_text(encoding='utf-8'))
    assert isinstance(reloaded.get('scenarios'), list), (
        'run_summary.json 的 scenarios 字段不是列表，结构损坏'
    )
    return path
