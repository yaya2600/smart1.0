//! 屏幕底栏：编码/解码、帧率、码率、累计、丢帧与首帧指标。
//!
//! 只做展示：所有数值由 `useScreenStream` 算好传入，这里不持有状态，
//! 也不做单位换算（`formatBytes` 是纯函数）。这样底栏可以在流参数变化时
//! 频繁重渲染而不影响拉帧链路。

import type { ScreenStats } from "../../lib/useScreenStream";
import { formatBytes } from "../../lib/payloadFormat";

/** 底栏入参；字段与舞台无耦合，全部来自屏幕流 hook 的返回值。 */
export interface ScreenFooterProps {
  /** 解码器实际使用的 codec 字符串；未配置时 null，展示为 `--`。 */
  codec: string | null;
  /** 解码路径文案（硬件 / 自动 / `--`），由页面换算后传入。 */
  decodeText: string;
  /** 实时统计：帧数、字节数、帧率、码率、丢帧与冻结次数。 */
  stats: ScreenStats;
  /** 首帧耗时文案（如 `123 ms`）；未收到帧时由页面传 `--`。 */
  firstFrameText: string;
}

/**
 * 渲染底栏指标。
 *
 * 分隔符用 `status-sep` 而不是边框：换行时边框会错位，分隔符可以跟着折行。
 */
export function ScreenFooter({ codec, decodeText, stats, firstFrameText }: ScreenFooterProps) {
  return (
    <div className="screen-foot tabular-nums">
      <span>
        编码 <span className="mono">{codec ?? "--"}</span>
        <span className="screen-foot-weak"> / 解码 {decodeText}</span>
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
    </div>
  );
}
