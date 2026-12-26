"""lib/m1_acceptance.py — M1 损伤链路自动验收的参数、报告 enrich 与归档。

复用 ``screen_udp_acceptance.py`` 的日志解析 / 阈值判定 / ``stats.md`` 渲染，
在其基础上补两块长跑验收需要的信息：

1. **资源趋势**：SmartLink 进程 RSS / 句柄 / GDI / USER / SQLite 在 10 分钟
   损伤链路期间的采样趋势（由 ``soak_report.analyze_samples`` 分析）；
2. **帧汇补充指标**：当日志只有 ``screen frame sink stats``（没有完整
   ChannelStats）时，补充 received/stored/malformed 增量与明确标注为代理的
   丢帧近似值，官方丢帧率仍沿用验收脚本的 source 标注。

本模块不启动进程；场景 41 负责编排，这里只做纯逻辑与报告写出。
"""

from __future__ import annotations

import importlib.util
import json
import math
import os
import sys
import time
from dataclasses import asdict, dataclass
from functools import lru_cache
from pathlib import Path
from typing import Any

from .app_boot import find_new_log_files
from .soak_monitor import SoakSample, _atomic_write_text, write_samples_csv
from .soak_report import render_metrics_table

#: 默认验收口径：10 分钟、每分钟采样、双向 100ms±20ms（约 200ms RTT）+ 3% 丢包。
DEFAULT_M1_DURATION_MINUTES = 10.0
DEFAULT_M1_SAMPLE_INTERVAL_MINUTES = 1.0
DEFAULT_IMPAIR_DELAY_MS = 100.0
DEFAULT_IMPAIR_JITTER_MS = 20.0
DEFAULT_IMPAIR_LOSS = 0.03
DEFAULT_IMPAIR_SEED = 37
M1_ENV_PREFIX = "SMARTLINK_M1_"
#: acceptance.render_markdown 的「读表说明」标题，资源章节插在它之前。
_READ_NOTES_HEADING = "\n## 读表说明\n"


@dataclass
class M1Settings:
    """M1 自动验收运行参数。"""

    duration_minutes: float = DEFAULT_M1_DURATION_MINUTES
    sample_interval_minutes: float = DEFAULT_M1_SAMPLE_INTERVAL_MINUTES
    impair_delay_ms: float = DEFAULT_IMPAIR_DELAY_MS
    impair_jitter_ms: float = DEFAULT_IMPAIR_JITTER_MS
    impair_loss: float = DEFAULT_IMPAIR_LOSS
    impair_seed: int = DEFAULT_IMPAIR_SEED
    out_dir: str | None = None


def validate_m1_settings(settings: M1Settings) -> None:
    """校验 M1 参数；非法抛 ``ValueError``。"""
    if not math.isfinite(settings.duration_minutes) or settings.duration_minutes <= 0:
        raise ValueError("--duration-minutes 必须是大于 0 的有限数")
    if (
        not math.isfinite(settings.sample_interval_minutes)
        or settings.sample_interval_minutes <= 0
    ):
        raise ValueError("--sample-interval-minutes 必须是大于 0 的有限数")
    if not math.isfinite(settings.impair_delay_ms) or settings.impair_delay_ms < 0:
        raise ValueError("--impair-delay-ms 不能为负")
    if not math.isfinite(settings.impair_jitter_ms) or settings.impair_jitter_ms < 0:
        raise ValueError("--impair-jitter-ms 不能为负")
    if not math.isfinite(settings.impair_loss) or not 0.0 <= settings.impair_loss <= 1.0:
        raise ValueError("--impair-loss 必须在 [0, 1] 内（0.03 表示 3%）")
    if isinstance(settings.impair_seed, bool) or not isinstance(settings.impair_seed, int):
        raise ValueError("--impair-seed 必须是整数")


def _env_float(env: dict[str, str], key: str, default: float) -> float:
    """读取浮点环境变量，空串回退默认值，非法文本报错。"""
    raw = env.get(key)
    if raw is None or str(raw).strip() == "":
        return default
    try:
        return float(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"环境变量 {key} 不是合法数字: {raw!r}") from exc


def _env_int(env: dict[str, str], key: str, default: int) -> int:
    """读取整数环境变量，空串回退默认值，非法文本报错。"""
    raw = env.get(key)
    if raw is None or str(raw).strip() == "":
        return default
    try:
        return int(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"环境变量 {key} 不是合法整数: {raw!r}") from exc


def settings_from_env(
    environ: dict[str, str] | None = None,
    *,
    prefix: str = M1_ENV_PREFIX,
) -> M1Settings:
    """从环境变量构造并校验 ``M1Settings``。"""
    env = os.environ if environ is None else environ
    settings = M1Settings(
        duration_minutes=_env_float(
            env, prefix + "DURATION_MINUTES", DEFAULT_M1_DURATION_MINUTES
        ),
        sample_interval_minutes=_env_float(
            env, prefix + "SAMPLE_INTERVAL_MINUTES", DEFAULT_M1_SAMPLE_INTERVAL_MINUTES
        ),
        impair_delay_ms=_env_float(env, prefix + "IMPAIR_DELAY_MS", DEFAULT_IMPAIR_DELAY_MS),
        impair_jitter_ms=_env_float(env, prefix + "IMPAIR_JITTER_MS", DEFAULT_IMPAIR_JITTER_MS),
        impair_loss=_env_float(env, prefix + "IMPAIR_LOSS", DEFAULT_IMPAIR_LOSS),
        impair_seed=_env_int(env, prefix + "IMPAIR_SEED", DEFAULT_IMPAIR_SEED),
        out_dir=(env.get(prefix + "OUT") or "").strip() or None,
    )
    validate_m1_settings(settings)
    return settings


def settings_to_env(settings: M1Settings) -> dict[str, str]:
    """把 ``M1Settings`` 序列化回环境变量。"""
    env = {
        M1_ENV_PREFIX + "DURATION_MINUTES": repr(settings.duration_minutes),
        M1_ENV_PREFIX + "SAMPLE_INTERVAL_MINUTES": repr(settings.sample_interval_minutes),
        M1_ENV_PREFIX + "IMPAIR_DELAY_MS": repr(settings.impair_delay_ms),
        M1_ENV_PREFIX + "IMPAIR_JITTER_MS": repr(settings.impair_jitter_ms),
        M1_ENV_PREFIX + "IMPAIR_LOSS": repr(settings.impair_loss),
        M1_ENV_PREFIX + "IMPAIR_SEED": str(int(settings.impair_seed)),
    }
    if settings.out_dir:
        env[M1_ENV_PREFIX + "OUT"] = str(settings.out_dir)
    return env


def describe_impairment(settings: M1Settings) -> str:
    """生成报告里的损伤链路描述（明确延迟、抖动、丢包与随机种子）。"""
    rtt_ms = settings.impair_delay_ms * 2.0
    return (
        f"UdpRelay 双向 delay={settings.impair_delay_ms:g}ms"
        f"±{settings.impair_jitter_ms:g}ms（约 {rtt_ms:g}ms RTT），"
        f"loss={settings.impair_loss * 100:g}%，seed={int(settings.impair_seed)}"
    )


@lru_cache(maxsize=1)
def load_acceptance_module():
    """加载 automatic-test/screen_udp_acceptance.py（根目录脚本，不在 lib 包内）。"""
    path = Path(__file__).resolve().parent.parent / "screen_udp_acceptance.py"
    spec = importlib.util.spec_from_file_location("screen_udp_acceptance_m1", path)
    if spec is None or spec.loader is None:
        raise ImportError(f"无法加载 {path}")
    module = importlib.util.module_from_spec(spec)
    # dataclass 解析前向引用时会查 sys.modules[cls.__module__]，必须先登记。
    sys.modules.setdefault(spec.name, module)
    spec.loader.exec_module(module)
    return module


def read_log_text(log_dir: str | Path, prefix: str, since: float) -> str:
    """拼接本轮前缀日志的全部文本（JSON tracing 行），供 acceptance 解析。"""
    chunks: list[str] = []
    for path in find_new_log_files(log_dir, prefix, since):
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        if text:
            chunks.append(text)
    return "\n".join(chunks)


def _snapshot_fields(snapshot: Any) -> dict[str, float]:
    """取快照字段（兼容 dataclass ``Snapshot`` 与 dict），只保留数值。"""
    fields = snapshot.get("fields") if isinstance(snapshot, dict) else getattr(snapshot, "fields", {})
    if not isinstance(fields, dict):
        return {}
    numeric: dict[str, float] = {}
    for key, value in fields.items():
        if isinstance(value, bool):
            continue
        if isinstance(value, (int, float)):
            numeric[str(key)] = float(value)
    return numeric


def frame_sink_supplement(snapshots: list[Any]) -> dict[str, Any] | None:
    """从帧汇快照估算 received/stored/malformed 增量与丢帧代理值。

    只统计带 ``received`` 与 ``stored`` 字段的快照；至少两条快照才产出增量，
    不足返回 ``None``。``sink_drop_proxy = (Δreceived - Δstored) / Δreceived``
    仅作参考（包含分片重组中帧与 malformed），不能替代通道层丢帧率。
    """
    rows: list[dict[str, float]] = []
    for snapshot in snapshots:
        fields = _snapshot_fields(snapshot)
        if "received" not in fields or "stored" not in fields:
            continue
        rows.append(fields)
    if len(rows) < 2:
        return None
    first, last = rows[0], rows[-1]
    received_delta = last.get("received", 0.0) - first.get("received", 0.0)
    stored_delta = last.get("stored", 0.0) - first.get("stored", 0.0)
    malformed_delta = last.get("malformed", 0.0) - first.get("malformed", 0.0)
    proxy: float | None = None
    if received_delta > 0:
        proxy = max(0.0, (received_delta - stored_delta) / received_delta)
    return {
        "snapshot_count": len(rows),
        "received_first": first.get("received"),
        "received_last": last.get("received"),
        "stored_first": first.get("stored"),
        "stored_last": last.get("stored"),
        "malformed_first": first.get("malformed"),
        "malformed_last": last.get("malformed"),
        "received_delta": received_delta,
        "stored_delta": stored_delta,
        "malformed_delta": malformed_delta,
        "sink_drop_proxy": proxy,
    }


def enrich_m1_result(
    result: dict[str, Any],
    *,
    resource_analysis: dict[str, Any],
    supplement: dict[str, Any] | None,
    samples: list[SoakSample] | list[dict[str, Any]],
    relay_dropped: int,
    require_drops: bool = True,
) -> dict[str, Any]:
    """把资源趋势 / 帧汇补充 / 注入丢包校验并入 acceptance 判定结果。"""
    result["resources"] = resource_analysis
    result["frame_sink_supplement"] = supplement
    result["samples"] = [
        sample.to_dict() if isinstance(sample, SoakSample) else dict(sample)
        for sample in samples
    ]
    reasons = result["verdict"]["reasons"]
    warnings = result["verdict"]["warnings"]
    if require_drops and relay_dropped <= 0:
        reasons.append("损伤链路中继没有触发注入丢包，3% 丢包注入未生效")
    resource_reasons = (resource_analysis.get("verdict") or {}).get("reasons") or []
    if resource_reasons and resource_analysis.get("metrics"):
        warnings.append("资源趋势告警：" + "；".join(str(item) for item in resource_reasons))
    result["verdict"]["status"] = "FAIL" if reasons else "PASS"
    return result


def _fmt(value: Any, digits: int = 2) -> str:
    """报告数字格式化：None 显示破折号。"""
    if value is None:
        return "—"
    if isinstance(value, (int, float)):
        number = float(value)
        if number.is_integer():
            return str(int(number))
        return f"{number:.{digits}f}"
    return str(value)


def render_resource_section(
    resource_analysis: dict[str, Any],
    *,
    sample_count: int | None = None,
) -> str:
    """渲染「资源趋势」章节（Markdown 文本）。"""
    metrics = resource_analysis.get("metrics") or {}
    verdict = resource_analysis.get("verdict") or {}
    reasons = verdict.get("reasons") or []
    warnings = verdict.get("warnings") or []
    lines: list[str] = ["## 资源趋势", ""]
    if sample_count is not None:
        lines.append(f"- 采样点数：{sample_count}")
        lines.append("")
    lines += render_metrics_table(metrics)
    lines.append("")
    if reasons:
        lines.append("资源判定：**FAIL**")
        lines.append("")
        for reason in reasons:
            lines.append(f"- {reason}")
    else:
        lines.append("资源判定：**PASS**（无阈值超限、无单调上涨）")
    if warnings:
        lines.append("")
        for warning in warnings:
            lines.append(f"- 警告：{warning}")
    lines.append("")
    return "\n".join(lines)


def render_supplement_section(supplement: dict[str, Any] | None) -> str:
    """渲染「帧汇补充指标」章节；无可用快照时说明原因。"""
    lines: list[str] = ["## 帧汇补充指标", ""]
    if not supplement:
        lines.append("（帧汇统计不足两条，无法计算增量；正式丢帧率以「统计摘要」为准）")
        lines.append("")
        return "\n".join(lines)
    proxy = supplement.get("sink_drop_proxy")
    proxy_text = "—" if proxy is None else f"{float(proxy) * 100:.2f}%"
    lines += [
        "| 指标 | 值 |",
        "| --- | --- |",
        f"| 帧汇统计行数 | {_fmt(supplement.get('snapshot_count'))} |",
        f"| received 首值 / 末值 | {_fmt(supplement.get('received_first'))} / {_fmt(supplement.get('received_last'))} |",
        f"| stored 首值 / 末值 | {_fmt(supplement.get('stored_first'))} / {_fmt(supplement.get('stored_last'))} |",
        f"| malformed 首值 / 末值 | {_fmt(supplement.get('malformed_first'))} / {_fmt(supplement.get('malformed_last'))} |",
        f"| received 增量 | {_fmt(supplement.get('received_delta'))} |",
        f"| stored 增量 | {_fmt(supplement.get('stored_delta'))} |",
        f"| malformed 增量 | {_fmt(supplement.get('malformed_delta'))} |",
        f"| 帧汇丢帧代理（(Δreceived-Δstored)/Δreceived） | {proxy_text} |",
        "",
        "> 帧汇丢帧代理只作参考，不是通道层丢帧率；正式判定以「统计摘要」中"
        "带来源标注的丢帧率为准。",
        "",
    ]
    return "\n".join(lines)


def render_m1_markdown(
    result: dict[str, Any],
    resource_analysis: dict[str, Any],
    supplement: dict[str, Any] | None,
) -> str:
    """在 acceptance.render_markdown 基础上插入资源趋势与帧汇补充章节。"""
    acceptance = load_acceptance_module()
    base = acceptance.render_markdown(result)
    samples = result.get("samples") or []
    resource_text = render_resource_section(
        resource_analysis, sample_count=len(samples) if samples else None
    )
    supplement_text = render_supplement_section(supplement)
    combined = resource_text + "\n" + supplement_text
    if _READ_NOTES_HEADING in base:
        base = base.replace(
            _READ_NOTES_HEADING, "\n" + combined + _READ_NOTES_HEADING, 1
        )
    else:
        base = base.rstrip() + "\n\n" + combined
    return base


def write_m1_reports(
    result: dict[str, Any],
    resource_analysis: dict[str, Any],
    supplement: dict[str, Any] | None,
    out_dir: str | Path,
) -> dict[str, Path]:
    """写出 ``stats.md`` / ``stats.json`` / ``resources.csv``，返回路径字典。"""
    target_dir = Path(out_dir).expanduser().resolve()
    target_dir.mkdir(parents=True, exist_ok=True)
    markdown = render_m1_markdown(result, resource_analysis, supplement)
    md_path = target_dir / "stats.md"
    json_path = target_dir / "stats.json"
    _atomic_write_text(md_path, markdown + "\n")
    _atomic_write_text(json_path, json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    csv_path = write_samples_csv(target_dir / "resources.csv", result.get("samples") or [])
    return {
        "out_dir": target_dir,
        "md": md_path,
        "json": json_path,
        "csv": csv_path,
    }


def build_m1_meta(
    *,
    settings: M1Settings,
    command: str,
    agent_id: str,
    profile: str,
    log_path: str,
    platform: str,
    width: int,
    height: int,
    fps: int,
    actual_duration_seconds: float | None = None,
) -> dict[str, Any]:
    """组装 acceptance ``meta``（运行信息），保留 stats.md 风格字段。"""
    acceptance = load_acceptance_module()
    return {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "mode": "auto_impairment",
        "command": command,
        "teamserver_log": log_path,
        "agent_id": agent_id,
        "profile": profile,
        "duration_seconds": settings.duration_minutes * 60.0,
        "actual_duration_seconds": actual_duration_seconds,
        "width": width,
        "height": height,
        "fps": fps,
        "platform": platform,
        "netem_command": describe_impairment(settings),
        "acceptance_min_avg_fps": acceptance.MIN_AVG_FPS,
        "acceptance_drop_rate_max": acceptance.DROP_RATE_PASS_MAX,
    }


def settings_dict(settings: M1Settings) -> dict[str, Any]:
    """``M1Settings`` 转 JSON 字典。"""
    return asdict(settings)
