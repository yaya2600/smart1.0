#!/usr/bin/env python3
"""
screen_udp_acceptance.py — SmartLink 屏幕 UDP M1 验收编排与日志判定。

职责边界：
- run 只负责编排与判定：提示操作员注入网络损伤、轮询 SmartLink 日志、
  调用 parse 逻辑产出 stats.json / stats.md。不注入网络损伤，不启停 SmartLink，
  也不向 SmartLink 控制台自动发命令。
- parse 只读取已有 SmartLink 日志，抽取 ChannelStats 与 channel 相关事件。

用法示例：
    python automatic-test/screen_udp_acceptance.py run \
        --agent-id 42 --duration 600 --teamserver-log logs/SmartLink-20261115-101500-12345.01.log
    python automatic-test/screen_udp_acceptance.py parse \
        --teamserver-log logs/SmartLink-20261115-101500-12345.01.log --agent-id 42

退出码：
    0 = PASS（验收达标）
    1 = FAIL（验收未达标）
    2 = 环境/参数错误（日志不存在、参数非法、操作员取消等）
"""

from __future__ import annotations

import argparse
import json
import logging
import platform
import re
import subprocess
import sys
import time
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path

# ---------------------------------------------------------------------------
# 验收阈值与默认参数
# 说明：阈值集中在模块级常量，改动验收口径只改这里，避免散落在判定逻辑中。
# ---------------------------------------------------------------------------

# M1 验收：通道层丢帧率 ≤ 5% 判通过。单位：比例（0.05 表示 5%）。
DROP_RATE_PASS_MAX = 0.05

# M1 验收：平均帧率 ≥ 20 fps 判通过。单位：帧/秒。
MIN_AVG_FPS = 20.0

# M1 验收：日志出现 PeerDead 即判失败（对端被判死说明链路已经中断）。
PEER_DEAD_IS_FATAL = True

# 默认验收时长：10 分钟。单位：秒。
DEFAULT_DURATION_SECONDS = 600.0

# 默认推流分辨率与帧率：仅作为验收元数据记录，不改变判定阈值。
DEFAULT_WIDTH = 1920
DEFAULT_HEIGHT = 1080
DEFAULT_FPS = 30

# run 子命令轮询日志的间隔。单位：秒。
DEFAULT_POLL_SECONDS = 5.0

# 提示操作员开启屏幕流后的宽限时间，留出日志落盘与首帧编码时间。单位：秒。
DEFAULT_START_GRACE_SECONDS = 3.0

# Linux netem 参数：单方向 100ms ± 20ms，往返约 200ms RTT。
DEFAULT_NETEM_DELAY = "100ms 20ms"

# Linux netem 丢包率：3%。
DEFAULT_NETEM_LOSS = "3%"

# 帧率合理性上限，超过该值视为日志字段异常，不参与平均帧率计算。单位：帧/秒。
MAX_SANE_FPS = 1000.0

# 进度日志的打印间隔。单位：秒。
PROGRESS_INTERVAL_SECONDS = 30.0

# 仓库根目录：脚本位于 automatic-test/ 下，因此取父目录的父目录。
REPO_ROOT = Path(__file__).resolve().parent.parent
AUTOTEST_DIR = REPO_ROOT / "automatic-test"
RUNS_DIR = AUTOTEST_DIR / "runs"

# 日志器：面向操作员的标准输出，JSON/Markdown 结果另落盘。
logger = logging.getLogger("screen-udp-acceptance")


def configure_logging() -> None:
    """初始化日志器；重复调用保持幂等，避免被导入时重复挂 handler。"""
    if logger.handlers:
        return
    handler = logging.StreamHandler(sys.stdout)
    handler.setFormatter(
        logging.Formatter("%(asctime)s [%(levelname)s] %(message)s", datefmt="%H:%M:%S")
    )
    logger.addHandler(handler)
    logger.setLevel(logging.INFO)
    logger.propagate = False


configure_logging()

# 去掉 tracing 日志里的 ANSI 颜色控制符，否则 JSON 前缀与字段匹配都会被干扰。
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")

# pretty 格式的 key=value 字段，例如 agent_id=42 fps=29.9。
FIELD_RE = re.compile(r'([A-Za-z_][A-Za-z0-9_]*)=("[^"]*"|\S+)')

# 行首 ISO8601 时间戳，兼容 Z、±HH:MM、±HHMM 以及空格分隔。
TIMESTAMP_RE = re.compile(
    r"^(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)"
)

# pretty tracing 的常规前缀：时间 级别 target: 消息正文。
MESSAGE_RE = re.compile(
    r"^\S+\s+(?:TRACE|DEBUG|INFO|WARN|WARNING|ERROR)\s+\S+:\s+(.*)$"
)

# ChannelStats 的字段名；日志里只要出现这些字段就按通道快照处理。
CHANNEL_FIELDS = (
    "datagrams_sent",
    "datagrams_received",
    "datagrams_rejected",
    "frames_sent",
    "frames_delivered",
    "frames_dropped",
    "fec_recoveries",
    "nacks_sent",
    "retransmits_sent",
    "idr_requests_received",
    "idr_requests_sent",
)

# 判定为通道快照所需的核心字段：hub 统计只有 sent/dropped_lagged/fps，
# 不会误命中这些 frames_*/fec_* 字段。
CHANNEL_CORE_FIELDS = (
    "frames_sent",
    "frames_delivered",
    "frames_dropped",
    "fec_recoveries",
    "datagrams_sent",
    "nacks_sent",
    "retransmits_sent",
)

# channel 相关事件匹配表：先匹配更具体的事件，避免 "frame dropped" 行里
# 的 "IDR request" 字样把事件误判成 idr_request_queued。
EVENT_PATTERNS = (
    ("peer_dead", ("peer considered dead",)),
    ("protocol_error", ("protocol error",)),
    ("frame_dropped", ("screen frame dropped",)),
    ("idr_request_queued", ("idr request queued",)),
    ("idr_request_refused", ("idr request refused",)),
    ("idr_request_failed", ("idr request failed",)),
    ("peer_requested_idr", ("peer requested an idr keyframe",)),
    ("channel_established", ("screen udp channel established",)),
    ("session_released", ("session released after idle timeout",)),
    ("send_failed", ("screen udp send failed",)),
    ("table_full", ("agent table full",)),
    ("channel_creation_failed", ("channel creation failed",)),
    ("session_key_unavailable", ("session key unavailable",)),
    ("datagram_rejected", ("datagram rejected",)),
    ("server_listening", ("screen udp server listening",)),
)


@dataclass
class Snapshot:
    """一条屏幕流统计快照：要么是完整 ChannelStats，要么是 hub 级 stats。"""

    # 快照类型：channel = 完整 ChannelStats；hub = screen stream stats 汇总行。
    kind: str
    # 解析出的 epoch 秒；解析失败时为 None，展示时退回原始文本。
    timestamp: float | None
    # 日志中的原始时间戳文本，便于人工对照。
    timestamp_text: str
    # 日志级别（INFO/WARN/...）。
    level: str
    # 日志字段中的 agent_id，可能为空（hub 汇总或非 agent 事件）。
    agent_id: str | None
    # 消息正文，已去掉 ANSI 与 tracing 前缀。
    message: str
    # 已转换为浮点数的统计字段，非数字字段不进入这里。
    fields: dict[str, float]
    # 原始日志行，作为证据保留。
    raw: str


@dataclass
class Event:
    """一条 channel 相关事件，例如 PeerDead、ProtocolError、IDR 请求。"""

    # 事件类型，取自 EVENT_PATTERNS 的 key。
    kind: str
    # 解析出的 epoch 秒；解析失败时为 None。
    timestamp: float | None
    # 日志中的原始时间戳文本。
    timestamp_text: str
    # 日志级别（INFO/WARN/...）。
    level: str
    # 事件所属 agent_id，可能为空。
    agent_id: str | None
    # 消息正文，已去掉 ANSI 与 tracing 前缀。
    message: str
    # 原始日志行，作为证据保留。
    raw: str


def as_float(value: object) -> float | None:
    """把日志字段尽量转成浮点数；失败返回 None，不抛异常。"""
    if isinstance(value, bool):
        # bool 是 int 的子类，日志里出现 true/false 时不应被当成 1/0 统计。
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str):
        text = value.strip().strip('"')
        if not text:
            return None
        try:
            return float(text)
        except ValueError:
            return None
    return None


def parse_timestamp(text: str) -> float | None:
    """解析 ISO8601 时间戳为 epoch 秒，兼容 Z、空格分隔与无冒号时区。"""
    if not text:
        return None
    value = text.strip()
    if value.endswith("Z"):
        value = value[:-1] + "+00:00"
    if " " in value and "T" not in value:
        value = value.replace(" ", "T", 1)
    # 把 +0800 形式补成 +08:00，datetime.fromisoformat 才认。
    if re.search(r"[+-]\d{4}$", value):
        value = value[:-5] + value[-5:-2] + ":" + value[-2:]
    try:
        return datetime.fromisoformat(value).timestamp()
    except ValueError:
        return None


def normalize_agent(value: object) -> str | None:
    """把 agent_id 统一成字符串，兼容 JSON 数字与字符串两种写法。"""
    if value is None:
        return None
    text = str(value).strip().strip('"')
    return text or None


def parse_line(cleaned: str, last_timestamp: float | None) -> dict[str, object]:
    """解析单行日志，返回时间戳、级别、字段、消息等中间结果。"""
    obj: dict[str, object] | None = None
    if cleaned.startswith("{"):
        try:
            parsed = json.loads(cleaned)
            if isinstance(parsed, dict):
                obj = parsed
        except json.JSONDecodeError:
            # 不是合法 JSON，退回 pretty 文本解析。
            obj = None

    fields: dict[str, object] = {}
    level = ""
    message = ""
    timestamp_text = ""

    if obj is not None:
        timestamp_text = str(obj.get("timestamp") or obj.get("time") or "")
        level = str(obj.get("level") or "").upper()
        inner = obj.get("fields")
        if isinstance(inner, dict):
            for key, value in inner.items():
                fields[str(key)] = value
        # 部分 tracing 配置把字段放在顶层，这里一并展开；fields 优先。
        for key, value in obj.items():
            if key in ("fields", "timestamp", "time", "level", "target", "span", "spans"):
                continue
            fields.setdefault(str(key), value)
        message = str(fields.get("message") or obj.get("message") or "")
    else:
        match = TIMESTAMP_RE.match(cleaned)
        if match:
            timestamp_text = match.group(1)
        level_match = re.search(r"\b(TRACE|DEBUG|INFO|WARN|WARNING|ERROR)\b", cleaned)
        if level_match:
            level = level_match.group(1).upper()
            if level == "WARNING":
                level = "WARN"
        for key, value in FIELD_RE.findall(cleaned):
            fields[key] = value.strip('"')
        message_match = MESSAGE_RE.match(cleaned)
        message = message_match.group(1) if message_match else cleaned

    if not message:
        message = str(fields.get("message") or cleaned)

    # Rust Debug 形式的 ChannelStats 常见于 debug 日志：
    # ChannelStats { datagrams_sent: 10, frames_delivered: 9, ... }
    if "ChannelStats" in cleaned:
        for key, value in re.findall(r"\b([a-z_]+)\s*:\s*(\d+)", cleaned):
            fields.setdefault(key, value)

    timestamp = parse_timestamp(timestamp_text)
    if timestamp is None:
        # 续行或没有时间戳的日志沿用上一行时间，便于计算观测时长。
        timestamp = last_timestamp

    return {
        "timestamp": timestamp,
        "timestamp_text": timestamp_text,
        "level": level,
        "agent_id": normalize_agent(fields.get("agent_id") or fields.get("agent")),
        "message": message,
        "fields": fields,
    }


def parse_log_text(text: str, agent_id: str | None) -> tuple[list[Snapshot], list[Event]]:
    """把整段日志解析成快照与事件列表；agent_id 非空时只保留匹配记录。"""
    snapshots: list[Snapshot] = []
    events: list[Event] = []
    last_timestamp: float | None = None
    wanted_agent = normalize_agent(agent_id)

    for raw_line in text.splitlines():
        cleaned = ANSI_RE.sub("", raw_line).lstrip("\ufeff").strip()
        if not cleaned:
            continue
        parsed = parse_line(cleaned, last_timestamp)
        timestamp = parsed["timestamp"]
        if isinstance(timestamp, float):
            last_timestamp = timestamp

        record_agent = parsed["agent_id"]
        if wanted_agent is not None and record_agent != wanted_agent:
            # 指定 agent 时，无 agent_id 的全局事件（如 server listening）也丢弃。
            continue

        numeric_fields: dict[str, float] = {}
        raw_fields = parsed["fields"]
        if isinstance(raw_fields, dict):
            for key, value in raw_fields.items():
                converted = as_float(value)
                if converted is not None:
                    numeric_fields[key] = converted

        message = str(parsed["message"])
        level = str(parsed["level"])
        lower = f"{message} {cleaned}".lower()

        kind: str | None = None
        if any(name in numeric_fields for name in CHANNEL_CORE_FIELDS):
            kind = "channel"
        elif "screen frame sink stats" in lower:
            # core/src/frame_sink.rs 每 5 秒打印的帧汇统计：带 fps，但只有
            # received/stored/malformed，没有通道层丢帧字段；按 hub 口径取 fps。
            kind = "hub"
        elif "screen stream stats" in lower or (
            "fps" in numeric_fields
            and (
                "dropped_lagged" in numeric_fields
                or "dropped_no_subscriber" in numeric_fields
            )
        ):
            kind = "hub"

        if kind is not None:
            snapshots.append(
                Snapshot(
                    kind=kind,
                    timestamp=timestamp if isinstance(timestamp, float) else None,
                    timestamp_text=str(parsed["timestamp_text"]),
                    level=level,
                    agent_id=record_agent,
                    message=message,
                    fields=numeric_fields,
                    raw=cleaned,
                )
            )

        for event_kind, needles in EVENT_PATTERNS:
            if any(needle in lower for needle in needles):
                events.append(
                    Event(
                        kind=event_kind,
                        timestamp=timestamp if isinstance(timestamp, float) else None,
                        timestamp_text=str(parsed["timestamp_text"]),
                        level=level,
                        agent_id=record_agent,
                        message=message,
                        raw=cleaned,
                    )
                )
                break

    return snapshots, events
def sort_records(records: list[object]) -> list[object]:
    """按时间戳排序；没有时间戳的记录保持原顺序放到最后。"""
    indexed = list(enumerate(records))
    indexed.sort(
        key=lambda pair: (
            getattr(pair[1], "timestamp", None) is None,
            getattr(pair[1], "timestamp", 0.0) or 0.0,
            pair[0],
        )
    )
    return [record for _, record in indexed]


def estimate_fps(
    channel: list[Snapshot], hub: list[Snapshot]
) -> tuple[float | None, str]:
    """估算平均帧率。

    优先用多条 ChannelStats 的 frames_delivered 累计量做差分；
    没有可用差分时退回 hub 级 `screen stream stats` 的 fps 均值。
    """
    timed = [snapshot for snapshot in channel if snapshot.timestamp is not None]
    total_dt = 0.0
    total_delivered = 0.0
    pairs = 0
    for previous, current in zip(timed, timed[1:]):
        dt = (current.timestamp or 0.0) - (previous.timestamp or 0.0)
        if dt <= 0:
            continue
        previous_delivered = previous.fields.get("frames_delivered")
        current_delivered = current.fields.get("frames_delivered")
        if previous_delivered is None or current_delivered is None:
            continue
        delta = current_delivered - previous_delivered
        if delta < 0:
            # 计数变小说明通道被 reset（例如 PeerDead 之后），这一对差分不可用。
            continue
        total_dt += dt
        total_delivered += delta
        pairs += 1

    if pairs > 0 and total_dt > 0:
        value = total_delivered / total_dt
        if 0 <= value <= MAX_SANE_FPS:
            return value, "channel_delta"

    fps_values = [
        value
        for value in (snapshot.fields.get("fps") for snapshot in hub)
        if value is not None and 0 < value <= MAX_SANE_FPS
    ]
    if fps_values:
        return sum(fps_values) / len(fps_values), "hub"
    return None, "unavailable"


def estimate_drop_rate(
    channel: list[Snapshot], hub: list[Snapshot]
) -> tuple[float | None, str]:
    """估算丢帧率。

    优先用最后一个 ChannelStats 的
    frames_dropped / (frames_delivered + frames_dropped)。
    没有完整通道统计时，用 hub 的
    (dropped_lagged + dropped_no_subscriber) / (sent + dropped_lagged + dropped_no_subscriber)
    作为近似值，并在报告中标注来源。
    """
    if channel:
        last = channel[-1]
        delivered = last.fields.get("frames_delivered")
        dropped = last.fields.get("frames_dropped")
        if delivered is not None and dropped is not None:
            denominator = delivered + dropped
            if denominator > 0:
                return dropped / denominator, "channel"

    if hub:
        last = hub[-1]
        sent = last.fields.get("sent")
        lagged = last.fields.get("dropped_lagged") or 0.0
        no_subscriber = last.fields.get("dropped_no_subscriber") or 0.0
        if sent is not None:
            denominator = sent + lagged + no_subscriber
            if denominator > 0:
                return (lagged + no_subscriber) / denominator, "hub_proxy"

    return None, "unavailable"


def build_result(
    meta: dict[str, object], snapshots: list[Snapshot], events: list[Event]
) -> dict[str, object]:
    """汇总快照与事件，计算指标并给出 PASS/FAIL 判定。"""
    sorted_snapshots = sort_records(snapshots)
    sorted_events = sort_records(events)
    channel = [item for item in sorted_snapshots if item.kind == "channel"]
    hub = [item for item in sorted_snapshots if item.kind == "hub"]

    avg_fps, fps_source = estimate_fps(channel, hub)
    drop_rate, drop_rate_source = estimate_drop_rate(channel, hub)

    last_channel = channel[-1] if channel else None
    metric_names = (
        "datagrams_sent",
        "datagrams_received",
        "datagrams_rejected",
        "frames_sent",
        "frames_delivered",
        "frames_dropped",
        "fec_recoveries",
        "nacks_sent",
        "retransmits_sent",
        "idr_requests_received",
        "idr_requests_sent",
    )
    metrics: dict[str, float | None] = {}
    for name in metric_names:
        metrics[name] = last_channel.fields.get(name) if last_channel is not None else None

    event_counts: dict[str, int] = {}
    for event in sorted_events:
        event_counts[event.kind] = event_counts.get(event.kind, 0) + 1

    timestamps = [
        record.timestamp
        for record in list(sorted_snapshots) + list(sorted_events)
        if record.timestamp is not None
    ]
    observed_span = None
    if timestamps:
        observed_span = round(max(timestamps) - min(timestamps), 3)

    summary: dict[str, object] = {
        "snapshot_count": len(sorted_snapshots),
        "channel_snapshot_count": len(channel),
        "hub_snapshot_count": len(hub),
        "event_count": len(sorted_events),
        "avg_fps": round(avg_fps, 3) if avg_fps is not None else None,
        "fps_source": fps_source,
        "drop_rate": round(drop_rate, 6) if drop_rate is not None else None,
        "drop_rate_source": drop_rate_source,
        "observed_span_seconds": observed_span,
        "peer_dead_count": event_counts.get("peer_dead", 0),
        "protocol_error_count": event_counts.get("protocol_error", 0),
        "frame_dropped_event_count": event_counts.get("frame_dropped", 0),
        "idr_request_queued_count": event_counts.get("idr_request_queued", 0),
        "channel_established_count": event_counts.get("channel_established", 0),
        "session_released_count": event_counts.get("session_released", 0),
        "event_counts": event_counts,
    }
    summary.update(metrics)

    verdict = judge(summary, meta)
    return {
        "meta": meta,
        "thresholds": {
            "drop_rate_max": DROP_RATE_PASS_MAX,
            "min_avg_fps": MIN_AVG_FPS,
            "peer_dead_fatal": PEER_DEAD_IS_FATAL,
        },
        "summary": summary,
        "verdict": verdict,
        "snapshots": [snapshot_to_dict(item) for item in sorted_snapshots],
        "events": [event_to_dict(item) for item in sorted_events],
    }


def judge(
    summary: dict[str, object], meta: dict[str, object]
) -> dict[str, list[str] | str]:
    """按 M1 阈值给出判定。reasons 非空即 FAIL，warnings 不影响判定。"""
    reasons: list[str] = []
    warnings: list[str] = []

    if int(summary["snapshot_count"]) == 0:
        agent = meta.get("agent_id")
        if agent:
            reasons.append(
                f"日志中没有匹配 agent_id={agent} 的屏幕流统计"
                "（检查 agent id、日志路径与日志级别）"
            )
        else:
            reasons.append("日志中未发现屏幕流统计（screen stream stats / ChannelStats）")

    peer_dead_count = int(summary["peer_dead_count"])
    if peer_dead_count > 0:
        if PEER_DEAD_IS_FATAL:
            reasons.append(f"出现 PeerDead {peer_dead_count} 次，链路已被判死")
        else:
            warnings.append(f"出现 PeerDead {peer_dead_count} 次")

    avg_fps = summary["avg_fps"]
    if avg_fps is None:
        reasons.append("无法估算平均帧率：既没有可差分的 ChannelStats，也没有 hub fps 快照")
    elif float(avg_fps) < MIN_AVG_FPS:
        reasons.append(
            f"平均帧率 {float(avg_fps):.2f} fps 低于阈值 {MIN_AVG_FPS:.0f} fps"
        )

    drop_rate = summary["drop_rate"]
    if drop_rate is None:
        warnings.append("无法计算丢帧率：缺少 frames_dropped/frames_delivered 与 hub sent 字段")
    elif float(drop_rate) > DROP_RATE_PASS_MAX:
        reasons.append(
            f"丢帧率 {float(drop_rate) * 100:.2f}% 超过阈值 {DROP_RATE_PASS_MAX * 100:.1f}%"
        )

    protocol_error_count = int(summary["protocol_error_count"])
    if protocol_error_count > 0:
        warnings.append(
            f"出现 ProtocolError {protocol_error_count} 次"
            "（可恢复错误，未单独判死，需人工确认画面是否受影响）"
        )

    if int(summary["channel_snapshot_count"]) == 0:
        warnings.append(
            "未找到完整 ChannelStats 快照：FEC/NACK/重传/IDR 指标不可用；"
            "帧率/丢帧率可能来自 hub 代理统计"
        )
    if summary["drop_rate_source"] == "hub_proxy":
        warnings.append(
            "丢帧率来自 hub 代理近似值"
            "（dropped_lagged+dropped_no_subscriber 占 sent 比例），不是通道层真实丢帧率"
        )
    if int(summary["frame_dropped_event_count"]) > 0:
        warnings.append(
            f"出现 {int(summary['frame_dropped_event_count'])} 次 frame dropped 事件，"
            "可能已触发 IDR 请求"
        )

    return {
        "status": "FAIL" if reasons else "PASS",
        "reasons": reasons,
        "warnings": warnings,
    }


def snapshot_to_dict(snapshot: Snapshot) -> dict[str, object]:
    """把 Snapshot 转成可 JSON 序列化的字典。"""
    return {
        "kind": snapshot.kind,
        "timestamp": snapshot.timestamp,
        "timestamp_text": snapshot.timestamp_text,
        "level": snapshot.level,
        "agent_id": snapshot.agent_id,
        "message": snapshot.message,
        "fields": snapshot.fields,
        "raw": snapshot.raw,
    }


def event_to_dict(event: Event) -> dict[str, object]:
    """把 Event 转成可 JSON 序列化的字典。"""
    return {
        "kind": event.kind,
        "timestamp": event.timestamp,
        "timestamp_text": event.timestamp_text,
        "level": event.level,
        "agent_id": event.agent_id,
        "message": event.message,
        "raw": event.raw,
    }


def escape_markdown(value: object) -> str:
    """转义 Markdown 表格里的竖线与换行，避免把表格撑坏。"""
    text = str(value).replace("\r", " ").replace("\n", " ")
    return text.replace("|", "\\|")


def display_time(record: dict[str, object]) -> str:
    """展示快照/事件时间：优先原始文本，其次本地时间格式化。"""
    text = str(record.get("timestamp_text") or "")
    if text:
        return text
    value = record.get("timestamp")
    if isinstance(value, (int, float)):
        return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(float(value)))
    return "—"


def format_number(value: object, digits: int = 2) -> str:
    """格式化数字：None 显示破折号，整数不补小数位。"""
    if value is None:
        return "—"
    if isinstance(value, (int, float)):
        number = float(value)
        if number.is_integer():
            return str(int(number))
        return f"{number:.{digits}f}"
    return escape_markdown(value)


def source_label(source: object) -> str:
    """把内部来源标识翻译成报告里的中文说明。"""
    mapping = {
        "channel_delta": "ChannelStats 累计量差分",
        "channel": "ChannelStats 累计值",
        "hub": "帧汇/hub 级 fps 均值",
        "hub_proxy": "hub 代理近似值",
        "unavailable": "不可用",
    }
    return mapping.get(str(source), str(source))
def render_markdown(result: dict[str, object]) -> str:
    """把判定结果渲染成中文 Markdown 报告。"""
    meta = result["meta"]
    summary = result["summary"]
    verdict = result["verdict"]
    thresholds = result["thresholds"]
    snapshots = result["snapshots"]
    events = result["events"]

    lines: list[str] = ["# SmartLink 屏幕 UDP M1 验收报告", "", "## 运行信息", ""]
    lines += ["| 项 | 值 |", "| --- | --- |"]
    lines.append(f"| 生成时间 | `{escape_markdown(meta.get('generated_at'))}` |")
    lines.append(f"| 模式 | `{escape_markdown(meta.get('mode') or '')}` |")
    if meta.get("command"):
        lines.append(f"| 执行命令 | `{escape_markdown(meta.get('command'))}` |")
    lines.append(f"| SmartLink 日志 | `{escape_markdown(meta.get('teamserver_log'))}` |")
    agent = meta.get("agent_id") or "（未过滤，统计全部 agent）"
    lines.append(f"| agent id | `{escape_markdown(agent)}` |")
    if meta.get("profile"):
        lines.append(f"| profile | `{escape_markdown(meta.get('profile'))}` |")
    if meta.get("duration_seconds") is not None:
        lines.append(f"| 验收时长 | {format_number(meta.get('duration_seconds'))} 秒 |")
    if meta.get("actual_duration_seconds") is not None:
        lines.append(
            f"| 实际观测时长 | {format_number(meta.get('actual_duration_seconds'))} 秒 |"
        )
    if meta.get("width") is not None:
        lines.append(
            "| 分辨率 / 帧率 | "
            f"{format_number(meta.get('width'))}x{format_number(meta.get('height'))}"
            f" @ {format_number(meta.get('fps'))} fps |"
        )
    if meta.get("platform"):
        lines.append(f"| DUT 平台 | {escape_markdown(meta.get('platform'))} |")
    if meta.get("netem_command"):
        lines.append(f"| 网络损伤命令 | `{escape_markdown(meta.get('netem_command'))}` |")

    lines += ["", "## 判定阈值", ""]
    lines += ["| 阈值 | 值 | 判定 |", "| --- | --- | --- |"]
    lines.append(
        f"| 丢帧率 | ≤ {float(thresholds['drop_rate_max']) * 100:.1f}% | 超过即 FAIL |"
    )
    lines.append(
        f"| 平均帧率 | ≥ {float(thresholds['min_avg_fps']):.0f} fps | 低于即 FAIL |"
    )
    lines.append(
        "| PeerDead | 出现即 FAIL | "
        + ("启用" if thresholds["peer_dead_fatal"] else "仅警告")
        + " |"
    )

    lines += ["", "## 判定", "", f"**{verdict['status']}**", ""]
    reasons = verdict["reasons"]
    warnings = verdict["warnings"]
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

    lines += ["## 统计摘要", "", "| 指标 | 值 |", "| --- | --- |"]
    lines.append(f"| 快照总数 | {summary['snapshot_count']} |")
    lines.append(f"| 通道快照（ChannelStats） | {summary['channel_snapshot_count']} |")
    lines.append(
        f"| hub 快照（screen stream stats / frame sink stats） | {summary['hub_snapshot_count']} |"
    )
    lines.append(f"| 观测时长 | {format_number(summary['observed_span_seconds'])} 秒 |")
    lines.append(
        f"| 平均帧率 | {format_number(summary['avg_fps'])} fps"
        f"（{source_label(summary['fps_source'])}） |"
    )
    drop_rate = summary["drop_rate"]
    drop_text = "—" if drop_rate is None else f"{float(drop_rate) * 100:.2f}%"
    lines.append(f"| 丢帧率 | {drop_text}（{source_label(summary['drop_rate_source'])}） |")
    lines.append(f"| frames_sent | {format_number(summary['frames_sent'])} |")
    lines.append(f"| frames_delivered | {format_number(summary['frames_delivered'])} |")
    lines.append(f"| frames_dropped | {format_number(summary['frames_dropped'])} |")
    lines.append(f"| fec_recoveries | {format_number(summary['fec_recoveries'])} |")
    lines.append(f"| nacks_sent | {format_number(summary['nacks_sent'])} |")
    lines.append(f"| retransmits_sent | {format_number(summary['retransmits_sent'])} |")
    lines.append(f"| idr_requests_sent | {format_number(summary['idr_requests_sent'])} |")
    lines.append(f"| idr_requests_received | {format_number(summary['idr_requests_received'])} |")
    lines.append(f"| datagrams_sent | {format_number(summary['datagrams_sent'])} |")
    lines.append(f"| datagrams_received | {format_number(summary['datagrams_received'])} |")
    lines.append(f"| datagrams_rejected | {format_number(summary['datagrams_rejected'])} |")
    lines.append(f"| PeerDead 次数 | {summary['peer_dead_count']} |")
    lines.append(f"| ProtocolError 次数 | {summary['protocol_error_count']} |")
    lines.append(f"| frame dropped 事件数 | {summary['frame_dropped_event_count']} |")
    lines.append(f"| IDR 请求排队事件数 | {summary['idr_request_queued_count']} |")
    lines.append(f"| channel established 次数 | {summary['channel_established_count']} |")
    lines.append(f"| session released 次数 | {summary['session_released_count']} |")

    lines += ["", "## 统计快照", ""]
    if not snapshots:
        lines.append("（无）")
    else:
        lines.append(
            "| # | 时间 | 类型 | 级别 | agent | fps | delivered | dropped | drop率 | "
            "FEC | NACK | 重传 | IDR请求 |"
        )
        lines.append(
            "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"
        )
        kind_label = {"channel": "ChannelStats", "hub": "hub"}
        for index, snapshot in enumerate(snapshots, start=1):
            fields = snapshot.get("fields") or {}
            delivered = fields.get("frames_delivered")
            dropped = fields.get("frames_dropped")
            row_drop = "—"
            if (
                isinstance(delivered, (int, float))
                and isinstance(dropped, (int, float))
                and delivered + dropped > 0
            ):
                row_drop = f"{dropped / (delivered + dropped) * 100:.2f}%"
            lines.append(
                "| "
                + " | ".join(
                    [
                        str(index),
                        escape_markdown(display_time(snapshot)),
                        kind_label.get(str(snapshot.get("kind")), str(snapshot.get("kind"))),
                        escape_markdown(snapshot.get("level")),
                        escape_markdown(snapshot.get("agent_id") or "—"),
                        format_number(fields.get("fps")),
                        format_number(delivered),
                        format_number(dropped),
                        row_drop,
                        format_number(fields.get("fec_recoveries")),
                        format_number(fields.get("nacks_sent")),
                        format_number(fields.get("retransmits_sent")),
                        format_number(fields.get("idr_requests_sent")),
                    ]
                )
                + " |"
            )

    lines += ["", "## 事件", ""]
    if not events:
        lines.append("（无）")
    else:
        lines.append("| # | 时间 | 事件 | 级别 | agent | 说明 |")
        lines.append("| --- | --- | --- | --- | --- | --- |")
        for index, event in enumerate(events, start=1):
            message = str(event.get("message") or "")
            if len(message) > 180:
                message = message[:177] + "..."
            lines.append(
                "| "
                + " | ".join(
                    [
                        str(index),
                        escape_markdown(display_time(event)),
                        escape_markdown(event.get("kind")),
                        escape_markdown(event.get("level")),
                        escape_markdown(event.get("agent_id") or "—"),
                        escape_markdown(message),
                    ]
                )
                + " |"
            )

    lines += [
        "",
        "## 读表说明",
        "",
        "- `ChannelStats` 全部为会话内累计值，`frames_delivered` 含 FEC 救回的帧。",
        "- 若日志包含 hub 级 `screen stream stats`，字段为 "
        "`sent` / `dropped_no_subscriber` / `dropped_lagged` / `malformed` / `fps`。",
        "- 若日志包含 `screen frame sink stats`（core 帧汇统计），字段为 "
        "`received` / `stored` / `malformed` / `fps`；只用于帧率兜底，"
        "不含通道层丢帧率。",
        "- 若日志未包含完整 `ChannelStats`，FEC/NACK/重传/IDR 指标会显示为不可用；"
        "此时帧率/丢帧率来自 hub 统计，报告中已标注来源。",
        "- 桌面静止时编码器会主动降帧（见 `docs/test-plan.md` 10.5），"
        "验收应在持续画面变化场景下进行。",
        "- `drop_rate` 的 hub 代理值只用于兜底，不能替代通道层真实丢帧率。",
        "",
    ]
    return "\n".join(lines)


def atomic_write_text(path: Path, text: str) -> None:
    """原子写文件：先写同目录临时文件再替换，避免中途失败留下半截报告。"""
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(text, encoding="utf-8")
    temporary.replace(path)


def write_outputs(
    result: dict[str, object], out_dir: Path
) -> dict[str, Path]:
    """写出 stats.json 与 stats.md，返回实际路径。"""
    out_dir = out_dir.expanduser().resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    json_path = out_dir / "stats.json"
    markdown_path = out_dir / "stats.md"
    atomic_write_text(
        json_path, json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    )
    atomic_write_text(markdown_path, render_markdown(result) + "\n")
    return {"out_dir": out_dir, "json": json_path, "md": markdown_path}


def local_now_iso() -> str:
    """本地时间 ISO8601 字符串，带时区偏移，便于报告审计。"""
    return time.strftime("%Y-%m-%dT%H:%M:%S%z")


def unique_run_dir(prefix: str) -> Path:
    """在 automatic-test/runs/ 下生成不冲突的结果目录。"""
    RUNS_DIR.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    candidate = RUNS_DIR / f"{prefix}-{stamp}"
    index = 1
    while candidate.exists():
        candidate = RUNS_DIR / f"{prefix}-{stamp}-{index}"
        index += 1
    return candidate


def resolve_profile(value: str) -> Path | None:
    """解析 profile 路径：绝对路径直接用，相对路径依次尝试当前目录与仓库根目录。"""
    path = Path(value).expanduser()
    candidates = [path] if path.is_absolute() else [Path.cwd() / path, REPO_ROOT / path]
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    return None


def resolve_teamserver_log(value: str | None) -> Path:
    """解析 SmartLink 日志路径；未显式指定时在 logs/ 下找最新的 *.log。"""
    if value:
        path = Path(value).expanduser()
        candidates = [path] if path.is_absolute() else [Path.cwd() / path, REPO_ROOT / path]
        for candidate in candidates:
            if candidate.is_file():
                return candidate.resolve()
        raise FileNotFoundError(f"SmartLink 日志不存在：{value}")

    search_roots = [REPO_ROOT / "logs"]
    candidates: list[Path] = []
    for root in search_roots:
        if root.is_dir():
            candidates.extend(path for path in root.rglob("*.log") if path.is_file())
    if not candidates:
        raise FileNotFoundError(
            "未指定 --teamserver-log，且在 exe 同级 logs/ 下没有找到 *.log；"
            "请在 profile 里启用 Logging.File，或用 --teamserver-log 显式指定"
        )
    return max(candidates, key=lambda path: path.stat().st_mtime).resolve()


def detect_linux_default_iface() -> str | None:
    """读取默认路由网卡名，供 netem 命令填充；失败返回 None。"""
    try:
        completed = subprocess.run(
            ["ip", "route", "show", "default"],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    match = re.search(r"\bdev\s+(\S+)", completed.stdout)
    return match.group(1) if match else None


def print_netem_instructions(iface: str | None) -> tuple[str, str | None, str | None]:
    """打印网络损伤命令/步骤，返回 (平台, 网卡, 实际使用的命令)。"""
    system = platform.system()
    if system == "Linux":
        chosen = iface or detect_linux_default_iface() or "<if>"
        add_command = (
            f"sudo tc qdisc add dev {chosen} root netem "
            f"delay {DEFAULT_NETEM_DELAY} loss {DEFAULT_NETEM_LOSS}"
        )
        replace_command = (
            f"sudo tc qdisc replace dev {chosen} root netem "
            f"delay {DEFAULT_NETEM_DELAY} loss {DEFAULT_NETEM_LOSS}"
        )
        delete_command = f"sudo tc qdisc del dev {chosen} root"
        logger.info("检测到 Linux DUT，请先注入网络损伤（单方向 100ms±20ms，往返约 200ms RTT）：")
        logger.info("  %s", add_command)
        logger.info("  若该网卡已有 qdisc，改用：%s", replace_command)
        logger.info("  验收结束后清理：%s", delete_command)
        return system, chosen, replace_command
    if system == "Windows":
        logger.info("检测到 Windows DUT，请用 clumsy 配置网络损伤：")
        logger.info("  1) 选择承载 SmartLink/agent 流量的网卡（屏幕 UDP 默认端口 2601）；")
        logger.info("  2) 延迟 200ms（若双向同时注入，每方向 100ms，合计约 200ms RTT）；")
        logger.info("  3) 丢包 3%；")
        logger.info("  4) 启动 clumsy，并用抓包或 tcping 确认规则已生效。")
        return system, None, None
    logger.warning("未识别的平台 %s，请手动注入 200ms RTT + 3% 丢包", system)
    return system, None, None


class TailReader:
    """按字节 offset 增量读取日志，避免每次轮询都从头解析。"""

    def __init__(self, path: Path) -> None:
        self.path = path
        # 从当前文件末尾开始，只统计本次验收新产生的日志。
        self.offset = path.stat().st_size

    def read_new(self) -> str:
        """读取自上次调用以来新增的内容；文件被轮转时从头读。"""
        size = self.path.stat().st_size
        if size < self.offset:
            logger.warning("日志文件变小（可能被轮转），从头重新读取")
            self.offset = 0
        with self.path.open("rb") as handle:
            handle.seek(self.offset)
            payload = handle.read()
            self.offset = handle.tell()
        return payload.decode("utf-8", errors="replace")


def print_verdict(result: dict[str, object], paths: dict[str, Path]) -> None:
    """把判定摘要打印到控制台。"""
    summary = result["summary"]
    verdict = result["verdict"]
    logger.info("=" * 64)
    logger.info("验收结论：%s", verdict["status"])
    fps_text = "—" if summary["avg_fps"] is None else f"{float(summary['avg_fps']):.2f}"
    logger.info(
        "平均帧率：%s fps（%s）", fps_text, source_label(summary["fps_source"])
    )
    if summary["drop_rate"] is None:
        drop_text = "—"
    else:
        drop_text = f"{float(summary['drop_rate']) * 100:.2f}%"
    logger.info(
        "丢帧率：%s（%s）", drop_text, source_label(summary["drop_rate_source"])
    )
    logger.info(
        "快照：%s（ChannelStats=%s，hub=%s）",
        summary["snapshot_count"],
        summary["channel_snapshot_count"],
        summary["hub_snapshot_count"],
    )
    logger.info(
        "PeerDead=%s，ProtocolError=%s，frame dropped=%s",
        summary["peer_dead_count"],
        summary["protocol_error_count"],
        summary["frame_dropped_event_count"],
    )
    for reason in verdict["reasons"]:
        logger.error("失败原因：%s", reason)
    for warning in verdict["warnings"]:
        logger.warning("警告：%s", warning)
    logger.info("结果文件：%s", paths["json"])
    logger.info("可读报告：%s", paths["md"])
    logger.info("=" * 64)


def verdict_exit_code(result: dict[str, object]) -> int:
    """判定转退出码：PASS=0，FAIL=1；环境错误由调用方返回 2。"""
    return 0 if result["verdict"]["status"] == "PASS" else 1


def cmd_parse(args: argparse.Namespace) -> int:
    """parse 子命令：从已有日志抽取统计并判定。"""
    try:
        log_path = resolve_teamserver_log(args.teamserver_log)
    except FileNotFoundError as error:
        logger.error("%s", error)
        return 2

    logger.info("读取 SmartLink 日志：%s", log_path)
    try:
        text = log_path.read_text(encoding="utf-8", errors="replace")
    except OSError as error:
        logger.error("读取日志失败：%s", error)
        return 2

    snapshots, events = parse_log_text(text, args.agent_id)
    out_dir = Path(args.out).expanduser() if args.out else unique_run_dir("screen-parse")
    meta: dict[str, object] = {
        "generated_at": local_now_iso(),
        "mode": "parse",
        "teamserver_log": str(log_path),
        "agent_id": normalize_agent(args.agent_id),
        "profile": None,
        "duration_seconds": None,
        "width": None,
        "height": None,
        "fps": None,
        "platform": platform.system(),
        "netem_command": None,
    }
    result = build_result(meta, snapshots, events)
    paths = write_outputs(result, out_dir)
    print_verdict(result, paths)
    return verdict_exit_code(result)


def cmd_run(args: argparse.Namespace) -> int:
    """run 子命令：只编排验收流程，不注入网络损伤。"""
    if args.duration <= 0:
        logger.error("--duration 必须大于 0，当前为 %s", args.duration)
        return 2
    if args.width <= 0 or args.height <= 0 or args.fps <= 0:
        logger.error(
            "分辨率与帧率必须为正数，当前 %sx%s @ %s fps",
            args.width,
            args.height,
            args.fps,
        )
        return 2

    profile_path = resolve_profile(args.profile)
    if profile_path is None:
        logger.error(
            "找不到 SmartLink profile：%s（相对路径会同时尝试当前目录与仓库根目录）",
            args.profile,
        )
        return 2
    logger.info("使用 profile：%s", profile_path)

    try:
        log_path = resolve_teamserver_log(args.teamserver_log)
    except FileNotFoundError as error:
        logger.error("%s", error)
        return 2
    logger.info("监听 SmartLink 日志：%s", log_path)

    system, iface, command = print_netem_instructions(args.iface)

    if not args.yes:
        try:
            answer = input("已注入 200ms RTT + 3% 丢包？输入 y 继续，其他取消：")
        except EOFError:
            logger.error("当前是非交互环境，请加 --yes 跳过确认")
            return 2
        if answer.strip().lower() not in ("y", "yes", "是"):
            logger.error("操作员取消，未开始验收")
            return 2

    logger.info("-" * 64)
    logger.info("请在 SmartLink UI 中打开该 agent 的屏幕页：")
    if args.agent_id:
        logger.info("  目标 agent id：%s", args.agent_id)
    else:
        logger.info("  未指定 --agent-id，将统计本段时间窗口内全部 agent 的屏幕流统计")
    logger.info(
        "  期望参数：%sx%s @ %s fps，持续 %.0f 秒（约 %.1f 分钟）",
        args.width,
        args.height,
        args.fps,
        args.duration,
        args.duration / 60.0,
    )
    logger.info(
        "  仅采集开启之后新产生的日志（当前文件偏移 %s 字节）",
        log_path.stat().st_size,
    )
    logger.info("-" * 64)

    reader = TailReader(log_path)
    time.sleep(DEFAULT_START_GRACE_SECONDS)

    captured: list[str] = []
    started = time.monotonic()
    next_progress = started + PROGRESS_INTERVAL_SECONDS
    while True:
        elapsed = time.monotonic() - started
        if elapsed >= args.duration:
            break
        # 单次睡眠不超过剩余时长，避免最后一段多等。
        time.sleep(min(DEFAULT_POLL_SECONDS, max(0.0, args.duration - elapsed)))
        chunk = reader.read_new()
        if chunk:
            captured.append(chunk)
        now = time.monotonic()
        if now >= next_progress:
            line_count = sum(item.count("\n") for item in captured)
            logger.info(
                "进度：%.0f/%.0f 秒，已采集 %d 行",
                min(now - started, args.duration),
                args.duration,
                line_count,
            )
            next_progress += PROGRESS_INTERVAL_SECONDS

    # 收尾再读一次，拿到最后一轮统计。
    captured.append(reader.read_new())
    text = "".join(captured)
    snapshots, events = parse_log_text(text, args.agent_id)

    out_dir = Path(args.out).expanduser() if args.out else unique_run_dir("screen")
    meta = {
        "generated_at": local_now_iso(),
        "mode": "run",
        "teamserver_log": str(log_path),
        "agent_id": normalize_agent(args.agent_id),
        "profile": str(profile_path),
        "duration_seconds": args.duration,
        "width": args.width,
        "height": args.height,
        "fps": args.fps,
        "platform": system,
        "netem_command": command,
    }
    result = build_result(meta, snapshots, events)
    paths = write_outputs(result, out_dir)
    print_verdict(result, paths)

    logger.info("验收结束，请清理网络损伤：")
    if system == "Linux":
        chosen = iface or "<if>"
        logger.info("  sudo tc qdisc del dev %s root", chosen)
    elif system == "Windows":
        logger.info("  关闭 clumsy，并确认网卡延迟/丢包规则已撤销")
    else:
        logger.info("  手动撤销 200ms RTT + 3% 丢包注入")

    return verdict_exit_code(result)


def build_arg_parser() -> argparse.ArgumentParser:
    """构造命令行解析器；子命令各自带示例，便于操作员直接照抄。"""
    parser = argparse.ArgumentParser(
        description="SmartLink 屏幕 UDP M1 验收编排与日志判定",
        epilog="退出码：0=PASS，1=FAIL，2=环境/参数错误",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    parse_parser = subparsers.add_parser(
        "parse",
        help="从已有 SmartLink 日志抽取屏幕流统计并判定",
        description="只读已有日志，产出 stats.json 与 stats.md，不启停任何进程。",
        epilog=(
            "示例：python automatic-test/screen_udp_acceptance.py parse "
            "--teamserver-log logs/SmartLink-20261115-101500-12345.01.log --agent-id 42"
        ),
    )
    parse_parser.add_argument(
        "--teamserver-log",
        required=True,
        help="SmartLink 日志文件路径（JSON tracing 或 pretty 文本均可）",
    )
    parse_parser.add_argument(
        "--agent-id",
        default=None,
        help="只统计指定 agent id；不指定则统计日志内全部屏幕流记录",
    )
    parse_parser.add_argument(
        "--out",
        default=None,
        help="结果目录，默认 automatic-test/runs/screen-parse-<时间戳>",
    )
    parse_parser.set_defaults(func=cmd_parse)

    run_parser = subparsers.add_parser(
        "run",
        help="跑一次屏幕 UDP M1 验收（只编排，不注入网络损伤）",
        description=(
            "提示操作员注入 200ms RTT + 3% 丢包并开启屏幕流，"
            "随后按 --duration 轮询日志并给出 PASS/FAIL 判定。"
        ),
        epilog=(
            "示例：python automatic-test/screen_udp_acceptance.py run "
            "--agent-id 42 --duration 600 --teamserver-log logs/SmartLink-20261115-101500-12345.01.log"
        ),
    )
    run_parser.add_argument(
        "--profile",
        default="profiles/havoc.yaotl",
        help="SmartLink profile 路径，默认 profiles/havoc.yaotl",
    )
    run_parser.add_argument(
        "--agent-id",
        default=None,
        help="目标 agent id；不指定则统计本段时间窗口内全部 agent",
    )
    run_parser.add_argument(
        "--duration",
        type=float,
        default=DEFAULT_DURATION_SECONDS,
        help="验收时长（秒），默认 600（10 分钟）",
    )
    run_parser.add_argument(
        "--width", type=int, default=DEFAULT_WIDTH, help="推流宽度，默认 1920"
    )
    run_parser.add_argument(
        "--height", type=int, default=DEFAULT_HEIGHT, help="推流高度，默认 1080"
    )
    run_parser.add_argument(
        "--fps", type=int, default=DEFAULT_FPS, help="推流帧率，默认 30"
    )
    run_parser.add_argument(
        "--teamserver-log",
        default=None,
        help="SmartLink 日志文件路径；不指定则在 logs/ 下找最新的 *.log",
    )
    run_parser.add_argument(
        "--out",
        default=None,
        help="结果目录，默认 automatic-test/runs/screen-<时间戳>",
    )
    run_parser.add_argument(
        "--yes",
        action="store_true",
        help="跳过操作员确认（网络损伤已注入时使用）",
    )
    run_parser.add_argument(
        "--iface",
        default=None,
        help="Linux 网卡名；不指定则读取默认路由自动探测",
    )
    run_parser.set_defaults(func=cmd_run)

    return parser


def main(argv: list[str] | None = None) -> int:
    """入口：解析参数并调度子命令，返回进程退出码。"""
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    sys.exit(main())