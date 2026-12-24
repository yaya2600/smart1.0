//! 屏幕底栏：编码/解码、帧率、码率、累计、丢帧与首帧指标。
//!
//! 同时提供独立底栏 `ScreenFooter` 与内联组件 `ScreenFooterInline`：
//! 嵌入统一工作台时由 `SessionStatusBar` 内联渲染，与「AGENT / 主机 / 就绪 / 提示」
//! 合并成单行状态条，不再底部叠两行浪费屏幕空间。

import type { EncodeBackendMode, ScreenStats, ScreenUdpMetrics } from "../../lib/useScreenStream";
import { formatCodecLabel } from "../../lib/screenDecoder";
import { formatBytes } from "../../lib/payloadFormat";

/** 底栏入参；字段与舞台无耦合，全部来自屏幕流 hook 的返回值。 */
export interface ScreenFooterProps {
  /** 解码器实际使用的 codec 字符串（如 `avc1.640032`）；未配置时 null，展示为 `--`。 */
  codec: string | null;
  /** Agent 侧编码器后端（硬件 / 软件 / null 未知）。 */
  encoderMode?: EncodeBackendMode;
  /** 解码路径文案（硬件 / 自动 / `--`），由页面换算后传入。 */
  decodeText: string;
  /** 实时统计：帧数、字节数、帧率、码率、丢帧与冻结次数。 */
  stats: ScreenStats;
  /** 首帧耗时文案（如 `123 ms`）；未收到帧时由页面传 `--`。 */
  firstFrameText: string;
  /** 屏幕 UDP 实时传输遥测（含往返延迟 RTT 与 FEC/NACK 计数）。 */
  udpMetrics?: ScreenUdpMetrics | null;
}

/** 拼接可读编码文案，如 `H.264 硬件 (High@5.0)` 或 `H.264 软件 (Main@4.0)`。 */
function formatEncodeSummary(codec: string | null, encoderMode?: EncodeBackendMode): string {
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
    return modeTag
      ? `${family} ${modeTag} (${profileLevel})`
      : `${family} (${profileLevel})`;
  }
  return modeTag ? `${codecLabel} ${modeTag}` : codecLabel;
}

/** 内联指标片段：直接嵌进工作台单行状态条，与主机状态合并成一行。 */
export function ScreenFooterInline({
  codec,
  encoderMode = null,
  decodeText,
  stats,
  firstFrameText,
  udpMetrics = null,
}: ScreenFooterProps) {
  const encodeSummary = formatEncodeSummary(codec, encoderMode);
  const encodeTitle = codec
    ? `编码格式：${encodeSummary}（WebCodecs 参数 ${codec}）`
    : "尚未收到关键帧 SPS";
  const resolutionText =
    stats.width && stats.height ? `${stats.width}×${stats.height}` : "--";
  const latencyText =
    udpMetrics?.udpActive
      ? udpMetrics.rttMs !== null
        ? `${udpMetrics.rttMs} ms`
        : "UDP"
      : "--";
  const latencyTitle = udpMetrics?.udpActive
    ? `UDP/KCP 实时通道活跃 · RTT ${udpMetrics.rttMs !== null ? `${udpMetrics.rttMs} ms` : "采样中"} · FEC 救回 ${udpMetrics.fecRecoveries} · NACK ${udpMetrics.nacksSent} · UDP 丢帧 ${udpMetrics.framesDropped}`
    : "当前未走 UDP 实时通道或尚未建链";
  return (
    <span className="workbench-status-metrics tabular-nums">
      <span title={encodeTitle}>
        编码 <span className="mono">{encodeSummary}</span>
        <span className="screen-foot-weak"> / 解码 {decodeText}</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span title="当前实际解码输出分辨率（切分辨率档位或切屏后实时刷新）">
        分辨率 <span className="mono">{resolutionText}</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span title={latencyTitle}>
        延迟 <span className="mono">{latencyText}</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span>
        帧率 <span className="mono">{stats.fps} fps</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span>
        码率 <span className="mono">{stats.bitrateKbps} kbit/s</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span>
        累计 <span className="mono">{formatBytes(stats.bytes)}</span>
        <span className="screen-foot-weak"> / {stats.frames} 帧</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span>
        丢帧 <span className="mono">{stats.droppedFrames}</span>
        <span className="screen-foot-weak"> / 冻结 {stats.frozenEpisodes} 次</span>
      </span>
      <span className="status-sep" aria-hidden="true" />
      <span>
        首帧 <span className="mono">{firstFrameText}</span>
      </span>
    </span>
  );
}

/**
 * 渲染独立底栏指标（供非工作台独立挂载场景使用）。
 *
 * 分隔符用 `status-sep` 而不是边框：换行时边框会错位，分隔符可以跟着折行。
 */
export function ScreenFooter(props: ScreenFooterProps) {
  return (
    <div className="screen-foot tabular-nums">
      <ScreenFooterInline {...props} />
    </div>
  );
}
