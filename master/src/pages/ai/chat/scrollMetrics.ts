//! 对话滚动几何的纯函数。
//!
//! 抽出来是为了能单测：判断“是否贴底”只看三个数字，不需要 DOM。
//! 阈值与 oh-scroll（OpenHands）取同一口径：距底部 80 px 内算贴底，
//! 这样轻微的内容抖动不会把自动跟随关掉。

/** 距底部小于该像素数视为贴底。单位：像素。 */
export const BOTTOM_THRESHOLD_PX = 80;

/** 滚动容器几何：只取判断贴底用到的三个量。 */
export interface ScrollMetrics {
  /** 当前滚动位置，单位像素。 */
  scrollTop: number;
  /** 内容总高度，单位像素。 */
  scrollHeight: number;
  /** 可视区高度，单位像素。 */
  clientHeight: number;
}

/** 到可视底部的剩余距离，单位像素；内容不足一屏时按 0 处理。 */
export function distanceToBottom(metrics: ScrollMetrics): number {
  const { scrollTop, scrollHeight, clientHeight } = metrics;
  return Math.max(0, scrollHeight - scrollTop - clientHeight);
}

/**
 * 是否贴底。
 *
 * 内容比可视区短时距离为 0，也判为贴底：这时没有可滚动的内容，
 * 新消息到达后应当直接跟随。
 */
export function isPinnedToBottom(metrics: ScrollMetrics): boolean {
  return distanceToBottom(metrics) < BOTTOM_THRESHOLD_PX;
}

/**
 * 上翻期间累计的新轮次数。
 *
 * 记下上翻那一刻的轮次总数，用当前总数相减；`null` 表示当前贴底，不计新内容。
 * 抽成纯函数是为了让「滚上去后收到三条回复，按钮显示 3」这条口径可测。
 */
export function countUnseenTurns(currentTurnCount: number, turnCountAtUnpin: number | null): number {
  if (turnCountAtUnpin === null) return 0;
  return Math.max(0, currentTurnCount - turnCountAtUnpin);
}
