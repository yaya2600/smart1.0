//! 输入框自动增高的纯计算：只把自然高度夹进区间，不碰 DOM。
//!
//! 抄 LobeChat / Cline 的输入区行为：一行起步、随内容长高、到上限转为内部滚动。
//! 抽成纯函数是为了能单测边界——高度算错的典型表现是「写到第三行突然跳一下」，
//! 或在右侧嵌入面板里把消息区挤没。

/** 输入框最小高度：一行正文加内边距。单位：像素。 */
export const COMPOSER_MIN_HEIGHT_PX = 44;

/** 输入框最大高度：超过后改为内部滚动，避免占满右侧面板。单位：像素。 */
export const COMPOSER_MAX_HEIGHT_PX = 200;

/**
 * textarea 上下边框的合计宽度。
 *
 * `scrollHeight` 含内边距但不含边框，而 `box-sizing: border-box` 的
 * `height` 含边框；不加这 2 px，内容刚够一行时也会冒出滚动条。
 */
export const COMPOSER_BORDER_PX = 2;

/** 把自然高度夹进 [最小, 最大]；非法值退回最小高度，避免写出 NaN 高度。 */
export function clampComposerHeight(naturalHeightPx: number, borderPx: number = COMPOSER_BORDER_PX): number {
  if (!Number.isFinite(naturalHeightPx) || naturalHeightPx <= 0) return COMPOSER_MIN_HEIGHT_PX;
  const boxHeight = naturalHeightPx + (Number.isFinite(borderPx) && borderPx > 0 ? borderPx : 0);
  return Math.min(COMPOSER_MAX_HEIGHT_PX, Math.max(COMPOSER_MIN_HEIGHT_PX, Math.round(boxHeight)));
}

/** 自然高度是否超过上限；超过时保留内部滚动条。 */
export function composerNeedsScroll(naturalHeightPx: number, borderPx: number = COMPOSER_BORDER_PX): boolean {
  if (!Number.isFinite(naturalHeightPx)) return false;
  const border = Number.isFinite(borderPx) && borderPx > 0 ? borderPx : 0;
  return naturalHeightPx + border > COMPOSER_MAX_HEIGHT_PX;
}
