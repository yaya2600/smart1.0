//! 屏幕底栏：编码/解码、帧率、码率、累计、丢帧与首帧指标。
//!
//! 同时提供独立底栏 `ScreenFooter` 与内联组件 `ScreenFooterInline`：
//! 嵌入统一工作台时由 `SessionStatusBar` 内联渲染，与「AGENT / 主机 / 就绪 / 提示」
//! 合并成单行状态条，不再底部叠两行浪费屏幕空间。

import type { EncodeBackendMode, ScreenStats, ScreenUdpMetrics } from "../../lib/useScreenStream";
import { formatBytes } from "../../lib/payloadFormat";
import {
  formatBitrateCompact,
  formatEncodeCompact,
  formatEncodeDetail,
  resolveScreenMetricTones,
  type ScreenMetricTone,
} from "../../lib/screenFooterFormat";

/** 把指标语义色档位转成附加类名。 */
function metricToneClass(tone: ScreenMetricTone): string {
  if (tone === "danger") return "flex-none whitespace-nowrap text-danger font-semibold";
  if (tone === "warn") return "flex-none whitespace-nowrap text-warning font-medium";
  return "flex-none whitespace-nowrap text-text";
}

/** 指标之间的细竖分隔线。 */
const SEP_CLASS = "w-px h-[11px] bg-line-strong flex-none";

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

/** 内联指标片段：直接嵌进工作台单行状态条，紧凑排布避免默认窗宽下截断丢帧与首帧。 */
export function ScreenFooterInline({
  codec,
  encoderMode = null,
  decodeText,
  stats,
  firstFrameText,
  udpMetrics = null,
}: ScreenFooterProps) {
  const encodeDetail = formatEncodeDetail(codec, encoderMode);
  const encodeCompact = formatEncodeCompact(codec, encoderMode, decodeText);
  const encodeTitle = codec
    ? `编码：${encodeDetail} · 解码：${decodeText}（WebCodecs 参数 ${codec}）`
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
  const bitrateText = formatBitrateCompact(stats.bitrateKbps);
  const trafficTitle = `当前码率 ${bitrateText}（${stats.bitrateKbps} kbit/s）· 已接收 ${formatBytes(stats.bytes)} / ${stats.frames} 帧`;
  const dropTitle = `渲染丢帧 ${stats.droppedFrames} 帧 · 冻结 ${stats.frozenEpisodes} 次 · 网络层丢帧与 FEC/NACK 见「延迟」明细`;
  const firstFrameTitle =
    firstFrameText === "--"
      ? "尚未收到首帧；首帧上屏后显示从进入桌面页到上屏的耗时"
      : `从进入桌面页到首帧上屏耗时 ${firstFrameText}${codec ? ` · 解码 ${decodeText}（${codec}）` : ""}`;
  const tones = resolveScreenMetricTones({
    encoderMode,
    rttMs: udpMetrics?.udpActive ? udpMetrics.rttMs : null,
    droppedFrames: stats.droppedFrames,
    frozenEpisodes: stats.frozenEpisodes,
  });
  return (
    <span className="inline-flex items-center gap-[7px] flex-1 min-w-0 overflow-hidden text-ellipsis tabular-nums">
      <span className={metricToneClass(tones.encode)} title={encodeTitle} aria-label={encodeTitle}>
        <span className="mono">{encodeCompact}</span>
      </span>
      <span className={SEP_CLASS} aria-hidden="true" />
      <span className={metricToneClass("normal")} title={`解码输出分辨率 ${resolutionText}`}>
        <span className="mono">{resolutionText}</span>
      </span>
      <span className={SEP_CLASS} aria-hidden="true" />
      <span className={metricToneClass(tones.latency)} title={latencyTitle}>
        延迟 <span className="mono">{latencyText}</span>
      </span>
      <span className={SEP_CLASS} aria-hidden="true" />
      <span className={metricToneClass("normal")} title={`实时解码帧率 ${stats.fps} fps`}>
        <span className="mono">{stats.fps} fps</span>
      </span>
      <span className={SEP_CLASS} aria-hidden="true" />
      <span className={metricToneClass("normal")} title={trafficTitle} aria-label={trafficTitle}>
        <span className="mono">{bitrateText}</span>
      </span>
      <span className={SEP_CLASS} aria-hidden="true" />
      <span className={metricToneClass(tones.drop)} title={dropTitle} aria-label={dropTitle}>
        丢帧 <span className="mono">{stats.droppedFrames}</span>
        {stats.frozenEpisodes > 0 ? (
          <span className="text-text-3"> / 冻 {stats.frozenEpisodes}</span>
        ) : null}
      </span>
      <span className={SEP_CLASS} aria-hidden="true" />
      <span className={metricToneClass("normal")} title={firstFrameTitle} aria-label={firstFrameTitle}>
        首帧 <span className="mono">{firstFrameText}</span>
      </span>
    </span>
  );
}

/**
 * 渲染独立底栏指标（供非工作台独立挂载场景使用）。
 *
 * 分隔符用独立的细竖线而不是边框：换行时边框会错位，分隔符可以跟着折行。
 */
export function ScreenFooter(props: ScreenFooterProps) {
  return (
    <div className="screen-foot tabular-nums">
      <ScreenFooterInline {...props} />
    </div>
  );
}
