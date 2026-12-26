"""lib/soak_report.py — 长跑采样趋势分析、阈值判定与 CSV/Markdown 报告。

判定口径（默认阈值见 ``SoakThresholds``，全部集中在顶部）：

- **阈值失败**：任一资源净增长超过硬上限、平均帧率低于下限、出现 PeerDead、
  或周期动作（断链恢复 / 开关视图）返回错误；
- **单调上涨失败**：采样点足够时，指标逐步不下降（允许每个指标各自的噪声带）
  且净增长超过最小泄漏增幅，即使尚未到硬上限也判失败；
- 缺失指标：Windows 上五项资源任一全程无有效值判失败；个别采样缺失只告警。

本模块不启动进程，输入是 ``SoakSample`` 列表，便于单测与复跑旧 CSV。
"""

from __future__ import annotations

import json
from dataclasses import asdict, dataclass
from pathlib import Path
from statistics import median
from typing import Any, Iterable

from .soak_monitor import (
    SoakSample,
    _atomic_write_text,
    write_samples_csv,
)


@dataclass(frozen=True)
class SoakThresholds:
    """长跑衰老判定阈值；单位与报告中展示一致。"""

    #: RSS 内存硬上限（净增长 MiB）、噪声带与最小单调泄漏增幅。
    rss_max_growth_mb: float = 64.0
    rss_noise_mb: float = 4.0
    rss_monotonic_min_mb: float = 8.0
    #: Windows 句柄数硬上限、噪声带与最小单调泄漏增幅。
    handles_max_growth: int = 200
    handles_noise: int = 8
    handles_monotonic_min: int = 20
    #: GDI 对象数硬上限、噪声带与最小单调泄漏增幅。
    gdi_max_growth: int = 100
    gdi_noise: int = 4
    gdi_monotonic_min: int = 10
    #: USER 对象数硬上限、噪声带与最小单调泄漏增幅。
    user_max_growth: int = 100
    user_noise: int = 4
    user_monotonic_min: int = 10
    #: SQLite 总字节硬上限（净增长 MiB）、噪声带与最小单调泄漏增幅。
    sqlite_max_growth_mb: float = 32.0
    sqlite_noise_mb: float = 1.0
    sqlite_monotonic_min_mb: float = 4.0
    #: 单调上涨至少需要的有效采样点数与严格递增步数占比（其余步允许在噪声内持平）。
    min_samples: int = 6
    monotonic_rise_ratio: float = 0.6
    #: 平均帧率下限（帧/秒）。
    min_fps: float = 5.0


#: 每个资源指标的分析配置：属性名、中文标签、单位、累计字节换算字段与阈值字段。
_METRIC_SPECS: tuple[tuple[str, str, str, dict[str, str]], ...] = (
    (
        "rss_mb",
        "RSS 内存",
        "MB",
        {
            "max": "rss_max_growth_mb",
            "noise": "rss_noise_mb",
            "monotonic_min": "rss_monotonic_min_mb",
        },
    ),
    (
        "handles",
        "句柄数",
        "",
        {
            "max": "handles_max_growth",
            "noise": "handles_noise",
            "monotonic_min": "handles_monotonic_min",
        },
    ),
    (
        "gdi_objects",
        "GDI 对象",
        "",
        {
            "max": "gdi_max_growth",
            "noise": "gdi_noise",
            "monotonic_min": "gdi_monotonic_min",
        },
    ),
    (
        "user_objects",
        "USER 对象",
        "",
        {
            "max": "user_max_growth",
            "noise": "user_noise",
            "monotonic_min": "user_monotonic_min",
        },
    ),
    (
        "sqlite_mb",
        "SQLite 体积",
        "MB",
        {
            "max": "sqlite_max_growth_mb",
            "noise": "sqlite_noise_mb",
            "monotonic_min": "sqlite_monotonic_min_mb",
        },
    ),
)

#: Windows 上必须采到的资源指标（非 Windows 时句柄/GDI/USER 只告警）。
_WINDOWS_REQUIRED_METRICS = {"rss_mb", "handles", "gdi_objects", "user_objects", "sqlite_mb"}


def _sample_value(sample: SoakSample | dict[str, Any], attr: str) -> Any:
    """从 dataclass 或字典取样；``sqlite_mb`` 由字节字段换算。"""
    if isinstance(sample, SoakSample):
        values = sample.to_dict()
    else:
        values = dict(sample)
    if attr == "sqlite_mb":
        raw = values.get("sqlite_bytes")
        if raw in (None, ""):
            return None
        try:
            return float(raw) / (1024 * 1024)
        except (TypeError, ValueError):
            return None
    value = values.get(attr)
    if value in (None, ""):
        return None
    try:
        return float(value)
    except (TypeError, ValueError):
        return None


def linear_slope_per_minute(times_seconds: Iterable[float], values: Iterable[float]) -> float:
    """最小二乘斜率（单位：值/分钟）；点数不足或时间不变化返回 0。"""
    pairs = [(float(t), float(v)) for t, v in zip(times_seconds, values)]
    if len(pairs) < 2:
        return 0.0
    n = len(pairs)
    mean_t = sum(t for t, _ in pairs) / n
    mean_v = sum(v for _, v in pairs) / n
    denom = sum((t - mean_t) ** 2 for t, _ in pairs)
    if denom <= 0:
        return 0.0
    slope_per_sec = sum((t - mean_t) * (v - mean_v) for t, v in pairs) / denom
    return slope_per_sec * 60.0


def is_monotonically_rising(
    values: list[float],
    *,
    noise: float,
    min_growth: float,
    min_samples: int = 6,
    rise_ratio: float = 0.6,
) -> bool:
    """判断序列是否呈「单调上涨」：允许噪声带内持平/微降，但整体不回落。

    条件：有效点 >= ``min_samples``；净增长 >= ``min_growth``；任一步下降不超过
    ``noise``；严格上涨的步数占比 >= ``rise_ratio``；最小二乘斜率 > 0。
    """
    if len(values) < max(2, min_samples):
        return False
    delta = values[-1] - values[0]
    if delta < min_growth:
        return False
    steps = list(zip(values, values[1:]))
    if any(cur < prev - noise for prev, cur in steps):
        return False
    rising = sum(1 for prev, cur in steps if cur > prev)
    if steps and rising / len(steps) < rise_ratio:
        return False
    if linear_slope_per_minute(range(len(values)), values) <= 0:
        return False
    return True


def analyze_samples(
    samples: list[SoakSample] | list[dict[str, Any]],
    thresholds: SoakThresholds | None = None,
    *,
    require_windows_metrics: bool = True,
    check_fps: bool = True,
    peer_dead_fatal: bool = True,
) -> dict[str, Any]:
    """分析采样序列，返回资源指标趋势、帧率摘要与 PASS/FAIL 判定。"""
    limits = thresholds or SoakThresholds()
    reasons: list[str] = []
    warnings: list[str] = []
    metrics: dict[str, dict[str, Any]] = {}

    if not samples:
        reasons.append("没有采样数据，无法判断资源趋势")
        return {
            "verdict": {"status": "FAIL", "reasons": reasons, "warnings": warnings},
            "metrics": metrics,
            "fps": {"count": 0, "avg": None, "median": None, "min": None, "max": None, "last": None},
            "peer_dead_total": 0,
        }

    for attr, label, unit, spec in _METRIC_SPECS:
        points: list[tuple[float, float]] = []
        missing = 0
        for sample in samples:
            value = _sample_value(sample, attr)
            if value is None:
                missing += 1
                continue
            elapsed = (
                sample.elapsed_seconds
                if isinstance(sample, SoakSample)
                else float(sample.get("elapsed_seconds") or 0.0)
            )
            points.append((elapsed, value))
        values = [value for _, value in points]
        times = [time for time, _ in points]
        max_growth = float(getattr(limits, spec["max"]))
        noise = float(getattr(limits, spec["noise"]))
        monotonic_min = float(getattr(limits, spec["monotonic_min"]))
        if not values:
            if require_windows_metrics and attr in _WINDOWS_REQUIRED_METRICS:
                reasons.append(f"{label} 全程没有有效采样")
            else:
                warnings.append(f"{label} 没有有效采样（当前平台可能不支持）")
            metrics[attr] = {
                "label": label,
                "unit": unit,
                "valid_count": 0,
                "missing_count": missing,
                "first": None,
                "last": None,
                "min": None,
                "max": None,
                "growth": None,
                "slope_per_minute": None,
                "monotonic": False,
                "limit": max_growth,
                "monotonic_min": monotonic_min,
            }
            continue
        growth = values[-1] - values[0]
        slope = linear_slope_per_minute(times, values) if len(values) >= 2 else 0.0
        monotonic = is_monotonically_rising(
            values,
            noise=noise,
            min_growth=monotonic_min,
            min_samples=limits.min_samples,
            rise_ratio=limits.monotonic_rise_ratio,
        )
        metrics[attr] = {
            "label": label,
            "unit": unit,
            "valid_count": len(values),
            "missing_count": missing,
            "first": round(values[0], 3),
            "last": round(values[-1], 3),
            "min": round(min(values), 3),
            "max": round(max(values), 3),
            "growth": round(growth, 3),
            "slope_per_minute": round(slope, 3),
            "monotonic": monotonic,
            "limit": max_growth,
            "monotonic_min": monotonic_min,
        }
        if missing:
            warnings.append(f"{label} 缺失 {missing}/{len(samples)} 个采样点")
        if growth > max_growth:
            reasons.append(
                f"{label}净增长 {growth:.2f}{unit} 超过阈值 {max_growth:.0f}{unit}"
            )
        if monotonic:
            reasons.append(
                f"{label}单调上涨（{values[0]:.2f} → {values[-1]:.2f}{unit}，"
                f"斜率 {slope:+.2f}{unit}/分钟）"
            )
        if len(values) < limits.min_samples and missing == 0:
            warnings.append(
                f"{label} 有效采样点 {len(values)} 个，少于单调检测所需 {limits.min_samples} 个"
            )

    fps_points: list[tuple[float, float]] = []
    for sample in samples:
        raw = sample.fps if isinstance(sample, SoakSample) else sample.get("fps")
        if raw in (None, ""):
            continue
        try:
            value = float(raw)
        except (TypeError, ValueError):
            continue
        elapsed = (
            sample.elapsed_seconds
            if isinstance(sample, SoakSample)
            else float(sample.get("elapsed_seconds") or 0.0)
        )
        fps_points.append((elapsed, value))
    fps_values = [value for _, value in fps_points]
    fps_summary: dict[str, Any] = {
        "count": len(fps_values),
        "avg": round(sum(fps_values) / len(fps_values), 3) if fps_values else None,
        "median": round(median(fps_values), 3) if fps_values else None,
        "min": round(min(fps_values), 3) if fps_values else None,
        "max": round(max(fps_values), 3) if fps_values else None,
        "last": round(fps_values[-1], 3) if fps_values else None,
        "limit": limits.min_fps,
    }
    if check_fps:
        if not fps_values:
            reasons.append("采样期间没有拿到帧率统计")
        else:
            avg_fps = float(fps_summary["avg"])
            if avg_fps < limits.min_fps:
                reasons.append(f"平均帧率 {avg_fps:.2f} fps 低于阈值 {limits.min_fps:.0f} fps")
            if float(fps_summary["min"]) < limits.min_fps:
                warnings.append(
                    f"最低帧率 {float(fps_summary['min']):.2f} fps 低于阈值"
                    f"（静态桌面节能属正常，需结合平均帧率判断）"
                )

    peer_dead_values = []
    for sample in samples:
        raw = sample.peer_dead if isinstance(sample, SoakSample) else sample.get("peer_dead")
        if raw not in (None, ""):
            try:
                peer_dead_values.append(int(raw))
            except (TypeError, ValueError):
                continue
    peer_dead_total = max(peer_dead_values) if peer_dead_values else 0
    if peer_dead_fatal and peer_dead_total > 0:
        reasons.append(f"出现 PeerDead {peer_dead_total} 次，链路曾被判死")

    return {
        "verdict": {
            "status": "FAIL" if reasons else "PASS",
            "reasons": reasons,
            "warnings": warnings,
        },
        "metrics": metrics,
        "fps": fps_summary,
        "peer_dead_total": peer_dead_total,
    }


def analyze_soak(
    samples: list[SoakSample] | list[dict[str, Any]],
    *,
    meta: dict[str, Any],
    events: list[dict[str, Any]] | None = None,
    thresholds: SoakThresholds | None = None,
    require_windows_metrics: bool = True,
) -> dict[str, Any]:
    """在资源/帧率分析之上合并周期动作结果，产出完整长跑报告结构。"""
    analysis = analyze_samples(
        samples,
        thresholds,
        require_windows_metrics=require_windows_metrics,
        check_fps=True,
        peer_dead_fatal=True,
    )
    event_list = list(events or [])
    for event in event_list:
        if str(event.get("status")) == "error":
            action = event.get("action") or "周期动作"
            detail = event.get("detail") or "未知错误"
            analysis["verdict"]["reasons"].append(f"{action} 失败: {detail}")
    if analysis["verdict"]["reasons"]:
        analysis["verdict"]["status"] = "FAIL"
    serialized_samples = [
        sample.to_dict() if isinstance(sample, SoakSample) else dict(sample)
        for sample in samples
    ]
    return {
        "meta": dict(meta),
        "thresholds": asdict(thresholds or SoakThresholds()),
        "verdict": analysis["verdict"],
        "metrics": analysis["metrics"],
        "fps": analysis["fps"],
        "peer_dead_total": analysis["peer_dead_total"],
        "samples": serialized_samples,
        "events": event_list,
    }


def _fmt(value: Any, digits: int = 2) -> str:
    """数字格式化：None 显示破折号，整数不补小数。"""
    if value is None:
        return "—"
    if isinstance(value, bool):
        return "是" if value else "否"
    if isinstance(value, (int, float)):
        number = float(value)
        if number.is_integer():
            return str(int(number))
        return f"{number:.{digits}f}"
    return str(value)


def _escape(value: Any) -> str:
    """转义 Markdown 表格竖线与换行。"""
    return str(value).replace("\r", " ").replace("\n", " ").replace("|", "\\|")


def render_metrics_table(metrics: dict[str, dict[str, Any]]) -> list[str]:
    """渲染资源指标趋势表（Markdown 行列表）。"""
    lines = [
        "| 指标 | 首值 | 末值 | 最小 | 最大 | 净增长 | 斜率/分钟 | 单调上涨 | 阈值 |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for key, item in metrics.items():
        unit = item.get("unit") or ""
        limit = item.get("limit")
        limit_text = "—" if limit is None else f"≤{_fmt(limit)}{unit}"
        lines.append(
            "| "
            + " | ".join(
                [
                    _escape(f"{item.get('label', key)}"),
                    f"{_fmt(item.get('first'))}{unit}",
                    f"{_fmt(item.get('last'))}{unit}",
                    f"{_fmt(item.get('min'))}{unit}",
                    f"{_fmt(item.get('max'))}{unit}",
                    f"{_fmt(item.get('growth'))}{unit}",
                    f"{_fmt(item.get('slope_per_minute'))}{unit}/min",
                    "是" if item.get("monotonic") else "否",
                    limit_text,
                ]
            )
            + " |"
        )
    return lines


def render_sample_table(samples: list[dict[str, Any]]) -> list[str]:
    """渲染逐采样点明细表。"""
    if not samples:
        return ["（无）"]
    lines = [
        "| # | 用时(s) | 墙钟 | 阶段 | RSS(MB) | 私有(MB) | 句柄 | GDI | USER | "
        "SQLite(B) | WAL(B) | fps | stored | malformed | PeerDead | 备注 |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- "
        "| --- | --- | --- | --- |",
    ]
    for sample in samples:
        lines.append(
            "| "
            + " | ".join(
                [
                    _escape(sample.get("sample_index")),
                    _fmt(sample.get("elapsed_seconds"), 1),
                    _escape(sample.get("wall_time") or "—"),
                    _escape(sample.get("phase") or "—"),
                    _fmt(sample.get("rss_mb")),
                    _fmt(sample.get("private_mb")),
                    _fmt(sample.get("handles")),
                    _fmt(sample.get("gdi_objects")),
                    _fmt(sample.get("user_objects")),
                    _fmt(sample.get("sqlite_bytes")),
                    _fmt(sample.get("sqlite_wal_bytes")),
                    _fmt(sample.get("fps")),
                    _fmt(sample.get("stored")),
                    _fmt(sample.get("malformed")),
                    _fmt(sample.get("peer_dead")),
                    _escape(sample.get("note") or ""),
                ]
            )
            + " |"
        )
    return lines


def render_event_table(events: list[dict[str, Any]]) -> list[str]:
    """渲染周期动作事件表（断链恢复 / 开关视图）。"""
    if not events:
        return ["（无）"]
    lines = [
        "| # | 用时(s) | 墙钟 | 动作 | 状态 | 说明 |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for index, event in enumerate(events, start=1):
        lines.append(
            "| "
            + " | ".join(
                [
                    str(index),
                    _fmt(event.get("elapsed_seconds"), 1),
                    _escape(event.get("wall_time") or "—"),
                    _escape(event.get("action") or "—"),
                    _escape(event.get("status") or "—"),
                    _escape(event.get("detail") or ""),
                ]
            )
            + " |"
        )
    return lines


def render_soak_markdown(report: dict[str, Any]) -> str:
    """把 ``analyze_soak`` 的结果渲染成中文 Markdown 报告。"""
    meta = report.get("meta") or {}
    verdict = report.get("verdict") or {}
    thresholds = report.get("thresholds") or {}
    fps = report.get("fps") or {}
    samples = report.get("samples") or []
    events = report.get("events") or []

    lines: list[str] = ["# SmartLink 屏幕长跑衰老压测报告", "", "## 运行信息", ""]
    lines += ["| 项 | 值 |", "| --- | --- |"]
    rows = [
        ("生成时间", meta.get("generated_at")),
        ("执行命令", meta.get("command")),
        ("计划时长", f"{_fmt(meta.get('duration_minutes'))} 分钟"),
        ("实际时长", f"{_fmt(meta.get('actual_duration_seconds'), 1)} 秒"),
        ("采样间隔", f"{_fmt(meta.get('sample_interval_minutes'))} 分钟"),
        ("采样点数", len(samples)),
        ("目标进程", f"PID {meta.get('pid') or '—'}（{meta.get('image_name') or '—'}）"),
        ("平台", meta.get("platform")),
        ("SmartLink 可执行文件", meta.get("app_exe")),
        ("profile", meta.get("profile")),
        ("运行目录", meta.get("run_dir")),
        ("报告目录", meta.get("out_dir")),
        (
            "周期断链",
            "关闭"
            if not meta.get("disconnect_minutes")
            else f"每 {_fmt(meta.get('disconnect_minutes'))} 分钟暂停 "
            f"{_fmt(meta.get('disconnect_seconds'))} 秒",
        ),
        (
            "周期开关视图",
            "关闭"
            if not meta.get("view_toggle_minutes")
            else f"每 {_fmt(meta.get('view_toggle_minutes'))} 分钟关闭 "
            f"{_fmt(meta.get('view_closed_seconds'))} 秒后重开",
        ),
        ("帧率下限", f"{_fmt(meta.get('min_fps'))} fps"),
    ]
    for label, value in rows:
        if value is None or value == "":
            continue
        lines.append(f"| {label} | `{_escape(value)}` |")

    lines += ["", "## 判定", "", f"**{verdict.get('status', 'FAIL')}**", ""]
    reasons = verdict.get("reasons") or []
    warnings = verdict.get("warnings") or []
    if reasons:
        lines.append("### 失败原因")
        lines.append("")
        for reason in reasons:
            lines.append(f"- {reason}")
        lines.append("")
    if warnings:
        lines.append("### 警告")
        lines.append("")
        for warning in warnings:
            lines.append(f"- {warning}")
        lines.append("")
    if not reasons and not warnings:
        lines.append("未发现异常。")
        lines.append("")

    lines += ["", "## 资源趋势摘要", ""]
    lines += render_metrics_table(report.get("metrics") or {})
    lines += [
        "",
        "判定口径：",
        "",
        f"- 阈值上限：RSS ≤ {_fmt(thresholds.get('rss_max_growth_mb'))} MB、"
        f"句柄 ≤ {_fmt(thresholds.get('handles_max_growth'))}、"
        f"GDI ≤ {_fmt(thresholds.get('gdi_max_growth'))}、"
        f"USER ≤ {_fmt(thresholds.get('user_max_growth'))}、"
        f"SQLite ≤ {_fmt(thresholds.get('sqlite_max_growth_mb'))} MB；",
        f"- 单调上涨：至少 {_fmt(thresholds.get('min_samples'))} 个有效采样点，"
        "净增长超过最小泄漏增幅且无超出噪声带的回落；",
        f"- 帧率：平均 ≥ {_fmt(thresholds.get('min_fps'))} fps；PeerDead 出现即失败。",
        "",
        "## 帧率摘要",
        "",
        "| 指标 | 值 |",
        "| --- | --- |",
        f"| 有效采样点 | {fps.get('count', 0)} |",
        f"| 平均帧率 | {_fmt(fps.get('avg'))} fps |",
        f"| 中位帧率 | {_fmt(fps.get('median'))} fps |",
        f"| 最低帧率 | {_fmt(fps.get('min'))} fps |",
        f"| 最高帧率 | {_fmt(fps.get('max'))} fps |",
        f"| 末次帧率 | {_fmt(fps.get('last'))} fps |",
        f"| PeerDead 次数 | {report.get('peer_dead_total', 0)} |",
        "",
        "## 周期动作",
        "",
    ]
    lines += render_event_table(events)
    lines += ["", "## 采样明细", ""]
    lines += render_sample_table(samples)
    lines += [
        "",
        "## 读表说明",
        "",
        "- 资源指标来自 SmartLink.exe 单进程采样（PowerShell + user32!GetGuiResources）。",
        "- SQLite 体积为主库 + `-wal` + `-shm` 之和，WAL 单列展示。",
        "- 帧率取日志 `screen frame sink stats` 每个采样窗口内多条 5 秒统计的平均值。",
        "- 断链只暂停本机 UDP 中继（默认 10 秒），小于 keepalive 判死阈值，不应出现 PeerDead。",
        "- 视图开关通过 WebView2 CDP 点击「桌面管理」打开 / 关闭屏幕标签，验证管线保温与重启。",
        "- 缺失采样（进程采样失败 / 无统计行）保留空字段并在备注说明，不伪造数值。",
        "",
    ]
    return "\n".join(lines)


def write_soak_reports(report: dict[str, Any], out_dir: str | Path) -> dict[str, Path]:
    """写出 ``soak.csv`` / ``soak.md`` / ``soak.json``，返回路径字典。"""
    target_dir = Path(out_dir).expanduser().resolve()
    target_dir.mkdir(parents=True, exist_ok=True)
    csv_path = write_samples_csv(target_dir / "soak.csv", report.get("samples") or [])
    md_path = target_dir / "soak.md"
    json_path = target_dir / "soak.json"
    _atomic_write_text(md_path, render_soak_markdown(report) + "\n")
    _atomic_write_text(json_path, json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return {"out_dir": target_dir, "csv": csv_path, "md": md_path, "json": json_path}
