"""场景 40：30 分钟屏幕推流长跑衰老压测。

持续屏幕推流，按周期断链恢复（本机 UDP 中继暂停 10 秒后恢复）与开关屏幕
视图（WebView2 CDP 关闭/重开「桌面管理」标签），每分钟采样并归档：

- SmartLink.exe 的 RSS / 私有内存 / Windows 句柄数 / GDI / USER 对象数；
- SQLite 主库 + WAL + SHM 体积；
- 日志 ``screen frame sink stats`` 帧率与 PeerDead 次数。

产物：``soak.csv``（边跑边追加 + 收尾整表）、``soak.md``、``soak.json``。
判定：任一资源净增长超阈值或呈单调上涨、平均帧率低于阈值、出现 PeerDead、
周期动作失败，都会判 FAIL 并输出原因。参数由 ``soak_test.py --duration-minutes``
写入 ``SMARTLINK_SOAK_*`` 环境变量；直接 ``test.py --scenario 40`` 时使用默认 30 分钟。

注意：默认长跑 30 分钟，不在 ``--scenario all`` 里自动执行（``LONG_RUNNING=True``）。
"""

from __future__ import annotations

import os
import platform
import sys
import time
from pathlib import Path

from lib import ScenarioSkipped
from lib.screen_session import ScreenSessionSettings, launch_screen_session
from lib.screen_udp_probe import UdpRelay
from lib.soak_monitor import (
    DEFAULT_IMAGE_NAME,
    SoakSample,
    append_sample_csv,
    collect_host_sample,
    count_log_occurrences,
    local_now_iso,
    new_run_dir,
    settings_from_env,
)
from lib.soak_report import (
    SoakThresholds,
    analyze_soak,
    write_soak_reports,
)
from lib.screen_view_control import run_view_control
from lib.wait import ScenarioFailed

DESCRIPTION = "30 分钟屏幕推流长跑衰老压测（RSS/句柄/GDI/USER/SQLite/帧率）"
WINDOWS_REQUIRED = True
#: 标记为长跑场景：test.py --scenario all 不自动执行，需显式 --scenario 40。
LONG_RUNNING = True

_CDP_PORT = 9333
_LOG_PREFIX = "master-soak"
#: 视图动作等待预算（秒）与断链暂停后的转发确认等待（秒）。
_VIEW_TIMEOUT_SECS = 25.0
_DISCONNECT_SETTLE_SECS = 0.3
_RESUME_CONFIRM_SECS = 1.0
_LOOP_POLL_SECS = 0.5
#: 日志里 PeerDead 的特征串（core/src/screen_udp.rs）。
_PEER_DEAD_NEEDLE = "peer considered dead"


def _record_event(
    events: list[dict],
    elapsed_seconds: float,
    action: str,
    status: str,
    detail: str = "",
) -> None:
    """追加一条周期动作事件（时间线会写进报告）。"""
    events.append(
        {
            "elapsed_seconds": round(max(0.0, elapsed_seconds), 3),
            "wall_time": local_now_iso(),
            "action": action,
            "status": status,
            "detail": detail,
        }
    )


def _sleep_with_guard(session, seconds: float) -> None:
    """在动作等待期间持续检查两侧进程存活，避免空等已崩溃的会话。"""
    deadline = time.monotonic() + max(0.0, seconds)
    while True:
        session.alive_guard()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return
        time.sleep(min(_LOOP_POLL_SECS, remaining))


def _build_meta(ctx, settings, out_dir: Path) -> dict:
    """组装报告运行信息；进程 / Agent 字段在会话建立后回填。"""
    command = os.environ.get("SMARTLINK_SOAK_COMMAND") or (
        "python automatic-test/test.py --scenario 40 --skip-unit"
    )
    return {
        "generated_at": local_now_iso(),
        "mode": "soak",
        "command": command,
        "duration_minutes": settings.duration_minutes,
        "actual_duration_seconds": 0.0,
        "sample_interval_minutes": settings.sample_interval_minutes,
        "disconnect_minutes": settings.disconnect_minutes,
        "disconnect_seconds": settings.disconnect_seconds,
        "view_toggle_minutes": settings.view_toggle_minutes,
        "view_closed_seconds": settings.view_closed_seconds,
        "min_fps": settings.min_fps,
        "platform": platform.system(),
        "image_name": DEFAULT_IMAGE_NAME,
        "app_exe": str(ctx.app.exe_path) if ctx.app is not None else "",
        "profile": str(ctx.app.profile_path) if ctx.app is not None else "",
        "run_dir": str(ctx.run_dir) if ctx.run_dir is not None else "",
        "out_dir": str(out_dir),
        "pid": None,
        "agent_id": "",
        "listener_port": None,
    }


def run(ctx) -> None:
    """启动屏幕流会话，执行长跑周期动作与采样，最后归档报告并给出判定。"""
    try:
        settings = settings_from_env()
    except ValueError as exc:
        raise ScenarioFailed(f"长跑参数非法: {exc}") from exc
    out_dir = (
        Path(settings.out_dir).expanduser().resolve()
        if settings.out_dir
        else new_run_dir("soak").resolve()
    )
    out_dir.mkdir(parents=True, exist_ok=True)
    csv_path = out_dir / "soak.csv"
    # 显式复用旧目录时先清掉旧 CSV，避免 live append 拼到上一轮数据后面。
    if csv_path.exists():
        csv_path.unlink()
    thresholds = SoakThresholds(min_fps=settings.min_fps)
    meta = _build_meta(ctx, settings, out_dir)
    samples: list[SoakSample] = []
    events: list[dict] = []
    failure: str | None = None
    session = None
    relay: UdpRelay | None = None
    start_monotonic: float | None = None

    def _elapsed() -> float:
        return time.monotonic() - start_monotonic if start_monotonic is not None else 0.0

    def take_sample(session_ref, phase: str = "steady") -> SoakSample:
        """采一次进程 + SQLite + 帧率统计并立即追加 CSV。"""
        assert session_ref.probe is not None
        rows = session_ref.probe.drain()
        fps: float | None = None
        stored: int | None = None
        malformed: int | None = None
        note = ""
        if rows:
            fps = sum(float(row["fps"]) for row in rows) / len(rows)
            stored = int(rows[-1]["stored"])
            malformed = int(rows[-1]["malformed"])
            if len(rows) > 1:
                note = f"rows={len(rows)}"
        else:
            note = "无新统计行"
        peer_dead = count_log_occurrences(
            session_ref.log_dir, _LOG_PREFIX, session_ref.since, _PEER_DEAD_NEEDLE
        )
        pid = session_ref.app_proc.pid if session_ref.app_proc is not None else None
        sample = collect_host_sample(
            sample_index=len(samples) + 1,
            elapsed_seconds=_elapsed(),
            phase=phase,
            pid=pid,
            db_path=session_ref.db_path,
            image_name=DEFAULT_IMAGE_NAME,
            note=note,
        )
        sample.fps = round(fps, 3) if fps is not None else None
        sample.stored = stored
        sample.malformed = malformed
        sample.peer_dead = peer_dead
        samples.append(sample)
        append_sample_csv(csv_path, sample)
        print(
            f"  [soak {sample.sample_index:02d}] t={sample.elapsed_seconds:6.1f}s "
            f"rss={sample.rss_mb if sample.rss_mb is not None else '—'}MB "
            f"handles={sample.handles if sample.handles is not None else '—'} "
            f"gdi={sample.gdi_objects if sample.gdi_objects is not None else '—'} "
            f"user={sample.user_objects if sample.user_objects is not None else '—'} "
            f"sqlite={sample.sqlite_bytes if sample.sqlite_bytes is not None else '—'}B "
            f"fps={sample.fps if sample.fps is not None else '—'} "
            f"phase={sample.phase}"
            + (f" note={sample.note}" if sample.note else ""),
            flush=True,
        )
        return sample

    def perform_disconnect(session_ref) -> None:
        """暂停中继 disconnect_seconds 秒，核对暂停期间零转发、恢复后继续转发。"""
        before_elapsed = _elapsed()
        _record_event(
            events,
            before_elapsed,
            "disconnect",
            "ok",
            f"pause relay for {settings.disconnect_seconds:.0f}s "
            f"(forwarded_from_agent={session_ref.relay.forwarded_from_agent})",
        )
        session_ref.relay.pause()
        _sleep_with_guard(session_ref, _DISCONNECT_SETTLE_SECS)
        paused_count = session_ref.relay.forwarded_from_agent
        _sleep_with_guard(session_ref, settings.disconnect_seconds)
        stayed_paused = session_ref.relay.forwarded_from_agent == paused_count
        session_ref.relay.resume()
        _sleep_with_guard(session_ref, _RESUME_CONFIRM_SECS)
        resumed_count = session_ref.relay.forwarded_from_agent
        resumed = resumed_count > paused_count
        status = "ok" if stayed_paused and resumed else "error"
        detail = (
            f"paused_forwarded={paused_count}, resumed_forwarded={resumed_count}"
        )
        if not stayed_paused:
            detail += "; 暂停期间中继仍在转发"
        if not resumed:
            detail += "; 恢复后中继未继续转发"
        _record_event(events, _elapsed(), "recover", status, detail)
        print(f"  [soak] 断链恢复: {status} ({detail})", flush=True)

    def perform_view_toggle(session_ref) -> None:
        """关闭屏幕视图，保温窗口内重开，记录两次 CDP 动作结果。"""
        closed = run_view_control(
            "close",
            agent_id=session_ref.demon_id,
            cdp_port=_CDP_PORT,
            timeout=_VIEW_TIMEOUT_SECS,
        )
        _record_event(
            events,
            _elapsed(),
            "view_close",
            "ok" if closed.get("ok") else "error",
            str(closed.get("detail") or ""),
        )
        if closed.get("ok"):
            _sleep_with_guard(session_ref, settings.view_closed_seconds)
        opened = run_view_control(
            "open",
            agent_id=session_ref.demon_id,
            cdp_port=_CDP_PORT,
            timeout=_VIEW_TIMEOUT_SECS,
        )
        _record_event(
            events,
            _elapsed(),
            "view_open",
            "ok" if opened.get("ok") else "error",
            str(opened.get("detail") or ""),
        )
        print(
            f"  [soak] 开关视图: close={'ok' if closed.get('ok') else 'FAIL'} "
            f"open={'ok' if opened.get('ok') else 'FAIL'}",
            flush=True,
        )

    try:
        relay = UdpRelay()
        session = launch_screen_session(
            ctx,
            settings=ScreenSessionSettings(
                log_prefix=_LOG_PREFIX,
                cdp_port=_CDP_PORT,
            ),
            relay=relay,
        )
        meta.update(
            {
                "pid": session.app_proc.pid if session.app_proc is not None else None,
                "agent_id": session.demon_id,
                "listener_port": session.listener_port,
            }
        )
        session.start_screen_stream(relay.local_port)
        if settings.view_toggle_minutes > 0:
            opened = run_view_control(
                "open",
                agent_id=session.demon_id,
                cdp_port=_CDP_PORT,
                timeout=_VIEW_TIMEOUT_SECS,
            )
            _record_event(
                events,
                0.0,
                "view_open",
                "ok" if opened.get("ok") else "error",
                "initial " + str(opened.get("detail") or ""),
            )
            if not opened.get("ok"):
                raise ScenarioFailed(
                    f"初始打开屏幕视图失败: {opened.get('detail') or '未知错误'}"
                )
        first = session.wait_first_stats()
        print(
            f"  [soak] 屏幕流就绪: agent_id={session.demon_id} "
            f"pid={meta['pid']} 首条 stored={first['stored']}",
            flush=True,
        )
        start_monotonic = time.monotonic()
        meta["started_at"] = local_now_iso()
        duration_seconds = settings.duration_minutes * 60.0
        sample_interval = settings.sample_interval_minutes * 60.0
        disconnect_interval = (
            settings.disconnect_minutes * 60.0 if settings.disconnect_minutes > 0 else None
        )
        view_interval = (
            settings.view_toggle_minutes * 60.0 if settings.view_toggle_minutes > 0 else None
        )
        end_monotonic = start_monotonic + duration_seconds
        next_sample = start_monotonic
        next_disconnect = (
            start_monotonic + disconnect_interval if disconnect_interval is not None else None
        )
        next_view = start_monotonic + view_interval if view_interval is not None else None

        while True:
            now = time.monotonic()
            session.alive_guard()
            if now >= end_monotonic:
                break
            if next_disconnect is not None and now >= next_disconnect and next_disconnect < end_monotonic:
                perform_disconnect(session)
                next_disconnect += disconnect_interval
                if next_disconnect <= time.monotonic():
                    next_disconnect = time.monotonic() + disconnect_interval
                continue
            if next_view is not None and now >= next_view and next_view < end_monotonic:
                perform_view_toggle(session)
                next_view += view_interval
                if next_view <= time.monotonic():
                    next_view = time.monotonic() + view_interval
                continue
            if now >= next_sample:
                take_sample(session)
                next_sample += sample_interval
                continue
            due = [
                value
                for value in (next_sample, next_disconnect, next_view, end_monotonic)
                if value is not None
            ]
            time.sleep(min(_LOOP_POLL_SECS, max(0.0, min(due) - now)))

        meta["actual_duration_seconds"] = round(_elapsed(), 3)
        take_sample(session, phase="final")
    except ScenarioSkipped:
        raise
    except Exception as exc:  # noqa: BLE001 - 区分会话失败与判定失败统一收尾
        meta["actual_duration_seconds"] = round(_elapsed(), 3)
        if isinstance(exc, ScenarioFailed):
            failure = str(exc)
        elif session is not None:
            failure = session.failure_description(exc)
        else:
            failure = f"{type(exc).__name__}: {exc}"
    finally:
        if session is not None:
            session.close()
        elif relay is not None:
            relay.close()

    if failure is not None:
        _record_event(events, _elapsed(), "session", "error", failure)
    report = analyze_soak(
        samples,
        meta=meta,
        events=events,
        thresholds=thresholds,
        require_windows_metrics=(sys.platform == "win32"),
    )
    paths = write_soak_reports(report, out_dir)
    print(
        f"  [soak] 判定={report['verdict']['status']} 采样={len(samples)} "
        f"报告={paths['md']} CSV={paths['csv']}",
        flush=True,
    )
    for reason in report["verdict"]["reasons"]:
        print(f"  [soak] 失败原因: {reason}", flush=True)
    for warning in report["verdict"]["warnings"]:
        print(f"  [soak] 警告: {warning}", flush=True)
    if failure is not None or report["verdict"]["status"] != "PASS":
        reason_text = failure or "; ".join(report["verdict"]["reasons"])
        raise ScenarioFailed(
            f"长跑压测未通过: {reason_text}\n报告: {paths['md']}\nCSV: {paths['csv']}"
        )
    print(
        f"  长跑 PASS：{len(samples)} 个采样点，报告 {paths['md']} / {paths['csv']}",
        flush=True,
    )
