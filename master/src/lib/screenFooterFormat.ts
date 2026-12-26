//! 屏幕底栏指标格式化纯函数：紧凑展示，避免工作台单行底栏在默认窗宽下截断关键指标。

import type { EncodeBackendMode } from "./useScreenStream.ts";
import { formatCodecLabel } from "./screenDecoder.ts";

/** 码率大于等于 1000 kbit/s 时切换为 Mbps 展示的阈值。 */
const BITRATE_MBPS_THRESHOLD_KBPS = 1000;

/** 屏幕底栏指标语义色档位。 */
export type ScreenMetricTone = "normal" | "warn" | "danger";

/** 往返延迟告警阈值（毫秒）：150ms 开始进入明显操作迟滞，300ms 标红提醒。 */
const LATENCY_WARN_MS = 150;
const LATENCY_DANGER_MS = 300;

/** 计算屏幕底栏关键指标的语义色（编码模式、延迟、丢帧/冻结）。 */
export function resolveScreenMetricTones(input: {
  encoderMode?: EncodeBackendMode;
  rttMs?: number | null;
  droppedFrames: number;
  frozenEpisodes: number;
}): { encode: ScreenMetricTone; latency: ScreenMetricTone; drop: ScreenMetricTone } {
  const encode: ScreenMetricTone = input.encoderMode === "software" ? "warn" : "normal";
  let latency: ScreenMetricTone = "normal";
  if (typeof input.rttMs === "number" && Number.isFinite(input.rttMs)) {
    if (input.rttMs >= LATENCY_DANGER_MS) latency = "danger";
    else if (input.rttMs >= LATENCY_WARN_MS) latency = "warn";
  }
  const drop: ScreenMetricTone =
    input.droppedFrames > 0 || input.frozenEpisodes > 0 ? "danger" : "normal";
  return { encode, latency, drop };
}

/** 把码率（kbit/s）压缩为易读短文案：9785 → `9.8 Mbps`，480 → `480 kbps`。 */
export function formatBitrateCompact(bitrateKbps: number): string {
  if (!Number.isFinite(bitrateKbps) || bitrateKbps <= 0) return "0 kbps";
  if (bitrateKbps >= BITRATE_MBPS_THRESHOLD_KBPS) {
    return `${(bitrateKbps / BITRATE_MBPS_THRESHOLD_KBPS).toFixed(1)} Mbps`;
  }
  return `${Math.round(bitrateKbps)} kbps`;
}

/** 拼接悬停提示用的完整编码摘要，如 `H.264 硬件 (High@5.1)`。 */
export function formatEncodeDetail(codec: string | null, encoderMode?: EncodeBackendMode): string {
  const codecLabel = formatCodecLabel(codec);
  const modeTag =
    encoderMode === "hardware" ? "硬件" : encoderMode === "software" ? "软件" : null;
  if (codecLabel === "--") {
    return modeTag ? `H.264 ${modeTag}` : "--";
  }
  const spaceIndex = codecLabel.indexOf(" ");
  if (spaceIndex > 0) {
    const family = codecLabel.slice(0, spaceIndex);
    const profileLevel = codecLabel.slice(spaceIndex + 1);
    return modeTag ? `${family} ${modeTag} (${profileLevel})` : `${family} (${profileLevel})`;
  }
  return modeTag ? `${codecLabel} ${modeTag}` : codecLabel;
}

/**
 * 拼接底栏单行用的紧凑编解码文案，如 `H.264 硬件/硬件`。
 *
 * 保留 `H.264` 族名与硬/软编解码信息，去掉括号里的 Profile@Level（放在 title 提示里），
 * 相比旧文案 `编码 H.264 硬件 (High@5.1) / 解码 硬件` 省出约 120px 宽度。
 */
export function formatEncodeCompact(
  codec: string | null,
  encoderMode: EncodeBackendMode | undefined,
  decodeText: string,
): string {
  const codecLabel = formatCodecLabel(codec);
  const family = codecLabel === "--" ? null : codecLabel.split(" ")[0];
  const modeTag =
    encoderMode === "hardware" ? "硬件" : encoderMode === "software" ? "软件" : null;
  const encodePart = family
    ? modeTag
      ? `${family} ${modeTag}`
      : family
    : modeTag
      ? `H.264 ${modeTag}`
      : "--";
  if (encodePart === "--" && decodeText === "--") return "--";
  return decodeText === "--" ? encodePart : `${encodePart}/${decodeText}`;
}
