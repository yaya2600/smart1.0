"""场景 41：M1 损伤链路 10 分钟正式验收（200ms RTT + 3% 丢包）。

复用场景 37 的本机 UDP 中继损伤能力：Specter 的屏幕 UDP 先发到
127.0.0.1:2607，中继双向注入 100ms±20ms 延迟与 3% 丢包后再转发到应用 2601，
因此不需要管理员权限的 clumsy / netem，也不依赖操作员手工开屏幕页。

验收流程：
1. 拉起 SmartLink + Specter（复用 ``lib.screen_session``），中继全程带损伤；
2. 推流持续 ``--duration-minutes``（默认 10 分钟），按采样间隔记录 SmartLink
   RSS / 句柄 / GDI / USER / SQLite 与帧汇帧率；
3. 日志交给 ``screen_udp_acceptance`` 解析，按其阈值判定平均 fps ≥ 20、
   丢帧率 ≤ 5%、0 PeerDead；
4. 产出 ``stats.md`` 风格报告（含执行命令、损伤命令、时长、帧率、丢帧率、
   PeerDead、资源趋势与帧汇补充指标）、``stats.json`` 与 ``resources.csv``。

场景 40 一样标记 ``LONG_RUNNING = True``，不随 ``--scenario all`` 自动执行；
入口脚本见 ``automatic-test/m1_acceptance.py``。
"""

from __future__ import annotations

import os
import platform
import sys
import time
from pathlib import Path

from lib import ScenarioSkipped
from lib.m1_acceptance import (
    build_m1_meta,
    enrich_m1_result,
    frame_sink_supplement,
    load_acceptance_module,
    read_log_text,
    settings_from_env,
    write_m1_reports,
)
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
)
from lib.soak_report import SoakThresholds, analyze_samples
from lib.app_boot import find_new_log_files
from lib.wait import ScenarioFailed

DESCRIPTION = "M1 损伤链路 10 分钟正式验收（200ms RTT + 3% 丢包）"
WINDOWS_REQUIRED = True
LONG_RUNNING = True

_CDP_PORT = 9333
_LOG_PREFIX = "master-m1"
_LOOP_POLL_SECS = 0.5
_PEER_DEAD_NEEDLE = "peer considered dead"


def _command_line(settings) -> str:
    """报告「执行命令」：优先取 CLI 包装器传入的完整命令行。"""
    return os.environ.get("SMARTLINK_M1_COMMAND") or (
        "python automatic-test/m1_acceptance.py "
        f"--duration-minutes {settings.duration_minutes:g} "
        f"--sample-interval-minutes {settings.sample_interval_minutes:g}"
    )


def run(ctx) -> None:
    """全程带损伤推流并采样，结束后用 acceptance 逻辑判定并归档 stats.md。"""
    try:
        settings = settings_from_env()
    except ValueError as exc:
        raise ScenarioFailed(f"M1 验收参数非法: {exc}") from exc
    out_dir = (
        Path(settings.out_dir).expanduser().resolve()
        if settings.out_dir
        else new_run_dir("m1-acceptance").resolve()
    )
    out_dir.mkdir(parents=True, exist_ok=True)
    csv_path = out_dir / "resources.csv"
    if csv_path.exists():
        csv_path.unlink()
    samples: list[SoakSample] = []
    session = None
    relay: UdpRelay | None = None
    start_monotonic: float | None = None
    failure: str | None = None
    log_text = ""
    relay_dropped = 0

    try:
        relay = UdpRelay(
            delay_ms=settings.impair_delay_ms,
            jitter_ms=settings.impair_jitter_ms,
            loss_rate=settings.impair_loss,
            seed=settings.impair_seed,
        )
        session = launch_screen_session(
            ctx,
            settings=ScreenSessionSettings(
                log_prefix=_LOG_PREFIX,
                cdp_port=_CDP_PORT,
            ),
            relay=relay,
        )
        session.start_screen_stream(relay.local_port)
        first = session.wait_first_stats()
        print(
            f"  [m1] 屏幕流就绪（损伤已生效）: agent_id={session.demon_id} "
            f"pid={session.app_proc.pid if session.app_proc is not None else '—'} "
            f"首条 stored={first['stored']}",
            flush=True,
        )
        start_monotonic = time.monotonic()
        start_wall = local_now_iso()
        duration_seconds = settings.duration_minutes * 60.0
        sample_interval = settings.sample_interval_minutes * 60.0
        end_monotonic = start_monotonic + duration_seconds
        next_sample = start_monotonic
        while True:
            now = time.monotonic()
            session.alive_guard()
            if now >= end_monotonic:
                break
            if now >= next_sample:
                rows = session.probe.drain() if session.probe is not None else []
                elapsed = now - start_monotonic
                sample = collect_host_sample(
                    sample_index=len(samples) + 1,
                    elapsed_seconds=elapsed,
                    phase="steady",
                    pid=session.app_proc.pid if session.app_proc is not None else None,
                    db_path=session.db_path,
                    image_name=DEFAULT_IMAGE_NAME,
                )
                fps = None
                stored = malformed = None
                note = ""
                if rows:
                    fps = sum(float(row["fps"]) for row in rows) / len(rows)
                    stored = int(rows[-1]["stored"])
                    malformed = int(rows[-1]["malformed"])
                    if len(rows) > 1:
                        note = f"rows={len(rows)}"
                else:
                    note = "无新统计行"
                sample.fps = round(fps, 3) if fps is not None else None
                sample.stored = stored
                sample.malformed = malformed
                sample.peer_dead = count_log_occurrences(
                    session.log_dir, _LOG_PREFIX, session.since, _PEER_DEAD_NEEDLE
                )
                sample.note = note
                samples.append(sample)
                append_sample_csv(csv_path, sample)
                print(
                    f"  [m1 {sample.sample_index:02d}] t={sample.elapsed_seconds:6.1f}s "
                    f"rss={sample.rss_mb if sample.rss_mb is not None else '—'}MB "
                    f"handles={sample.handles if sample.handles is not None else '—'} "
                    f"gdi={sample.gdi_objects if sample.gdi_objects is not None else '—'} "
                    f"user={sample.user_objects if sample.user_objects is not None else '—'} "
                    f"sqlite={sample.sqlite_bytes if sample.sqlite_bytes is not None else '—'}B "
                    f"fps={sample.fps if sample.fps is not None else '—'}",
                    flush=True,
                )
                next_sample += sample_interval
                continue
            time.sleep(min(_LOOP_POLL_SECS, max(0.0, min(next_sample, end_monotonic) - now)))
        # 收尾一次采样，把最后一个统计窗口纳入资源趋势。
        final_elapsed = time.monotonic() - start_monotonic
        final_rows = session.probe.drain() if session.probe is not None else []
        final_sample = collect_host_sample(
            sample_index=len(samples) + 1,
            elapsed_seconds=final_elapsed,
            phase="final",
            pid=session.app_proc.pid if session.app_proc is not None else None,
            db_path=session.db_path,
            image_name=DEFAULT_IMAGE_NAME,
            note="收尾采样",
        )
        if final_rows:
            final_sample.fps = round(
                sum(float(row["fps"]) for row in final_rows) / len(final_rows), 3
            )
            final_sample.stored = int(final_rows[-1]["stored"])
            final_sample.malformed = int(final_rows[-1]["malformed"])
        final_sample.peer_dead = count_log_occurrences(
            session.log_dir, _LOG_PREFIX, session.since, _PEER_DEAD_NEEDLE
        )
        samples.append(final_sample)
        append_sample_csv(csv_path, final_sample)
        session.alive_guard()
        relay_dropped = relay.dropped_from_agent + relay.dropped_to_agent
        log_text = read_log_text(session.log_dir, _LOG_PREFIX, session.since)
        meta_actual = round(final_elapsed, 3)
        meta_started = start_wall
    except ScenarioSkipped:
        raise
    except Exception as exc:  # noqa: BLE001 - 失败也要尽量归档现场报告
        if isinstance(exc, ScenarioFailed):
            failure = str(exc)
        elif session is not None:
            failure = session.failure_description(exc)
        else:
            failure = f"{type(exc).__name__}: {exc}"
        if session is not None:
            log_text = read_log_text(session.log_dir, _LOG_PREFIX, session.since)
            if relay is not None:
                relay_dropped = relay.dropped_from_agent + relay.dropped_to_agent
        meta_actual = (
            round(time.monotonic() - start_monotonic, 3)
            if start_monotonic is not None
            else 0.0
        )
        meta_started = local_now_iso()
    finally:
        if session is not None:
            session.close()
        elif relay is not None:
            relay.close()

    acceptance = load_acceptance_module()
    profile = str(ctx.app.profile_path) if ctx.app is not None else ""
    if session is not None:
        log_files = find_new_log_files(session.log_dir, _LOG_PREFIX, session.since)
        log_path = "; ".join(str(path) for path in log_files) or str(session.log_dir)
        agent_id = str(session.agent_id) if session.agent_id is not None else ""
    else:
        log_path = ""
        agent_id = ""
    meta = build_m1_meta(
        settings=settings,
        command=_command_line(settings),
        agent_id=agent_id,
        profile=profile,
        log_path=log_path,
        platform=platform.system(),
        width=acceptance.DEFAULT_WIDTH,
        height=acceptance.DEFAULT_HEIGHT,
        fps=acceptance.DEFAULT_FPS,
        actual_duration_seconds=meta_actual,
    )
    meta["started_at"] = meta_started
    snapshots, events = acceptance.parse_log_text(log_text, agent_id or None)
    result = acceptance.build_result(meta, snapshots, events)
    resource_analysis = analyze_samples(
        samples,
        SoakThresholds(),
        require_windows_metrics=(sys.platform == "win32"),
        check_fps=False,
        peer_dead_fatal=False,
    )
    supplement = frame_sink_supplement(snapshots)
    result = enrich_m1_result(
        result,
        resource_analysis=resource_analysis,
        supplement=supplement,
        samples=samples,
        relay_dropped=relay_dropped,
    )
    if failure is not None:
        result["verdict"]["reasons"].append(f"运行失败: {failure}")
        result["verdict"]["status"] = "FAIL"
    if relay is not None:
        result["relay"] = {
            "forwarded_from_agent": relay.forwarded_from_agent,
            "forwarded_to_agent": relay.forwarded_to_agent,
            "dropped_from_agent": relay.dropped_from_agent,
            "dropped_to_agent": relay.dropped_to_agent,
        }
    paths = write_m1_reports(result, resource_analysis, supplement, out_dir)
    summary = result["summary"]
    verdict = result["verdict"]
    fps_text = "—" if summary.get("avg_fps") is None else f"{float(summary['avg_fps']):.2f}"
    drop_text = (
        "—"
        if summary.get("drop_rate") is None
        else f"{float(summary['drop_rate']) * 100:.2f}%"
    )
    print(
        f"  [m1] 判定={verdict['status']} 平均帧率={fps_text} fps "
        f"丢帧率={drop_text}（{summary.get('drop_rate_source')}） "
        f"PeerDead={summary.get('peer_dead_count')} 注入丢包={relay_dropped} "
        f"采样={len(samples)} 报告={paths['md']}",
        flush=True,
    )
    for reason in verdict["reasons"]:
        print(f"  [m1] 失败原因: {reason}", flush=True)
    for warning in verdict["warnings"]:
        print(f"  [m1] 警告: {warning}", flush=True)
    if verdict["status"] != "PASS":
        raise ScenarioFailed(
            "M1 损伤链路验收未通过: "
            + "; ".join(verdict["reasons"])
            + f"\n报告: {paths['md']}\nJSON: {paths['json']}"
        )
    print(
        f"  M1 PASS：报告 {paths['md']} / {paths['json']} / {paths['csv']}",
        flush=True,
    )
