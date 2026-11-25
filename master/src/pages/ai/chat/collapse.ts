//! 长回答折叠的判定；只做数值比较，便于单测。

/** 折叠后的可见高度（px）：约 12 行正文，再长就会把输入框顶出视野。 */
export const COLLAPSED_MAX_HEIGHT = 520;

/** 判定余量（px）：只多出一两行时不弹「展开全文」，避免短回答被打断。 */
export const COLLAPSE_SLACK = 48;

/**
 * 内容高度是否值得折叠。
 *
 * 用实际渲染高度而不是字符数：同一段回答在窄面板里很高、在宽面板里可能不高，
 * 只按字数判断会让宽屏用户也看到多余的折叠按钮。非法高度一律不折叠。
 */
export function shouldCollapse(contentHeight: number): boolean {
  if (!Number.isFinite(contentHeight)) return false;
  return contentHeight > COLLAPSED_MAX_HEIGHT + COLLAPSE_SLACK;
}
