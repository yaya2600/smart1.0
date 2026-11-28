// 首页概览的纯函数：面板脚文案、表头 aria-sort、错误摘要。
// 不依赖 React，便于单测，也避免这些细节挤在主组件里。
import type { FilterState, SortKey } from "../../../lib/sessionFilter";

/** 面板脚汇总文案：「显示 N 项 · 共 M 项」。 */
// 数字直接拼中文，不做千分位：会话量级最多几千，分隔符反而干扰扫读。
// 用「项」而不是「会话」：同一张表里还有 SSH / RDP 远程目标行，
// 只写会话会在表里有目标行时给出「显示 0 个会话」的错数（P14 截图）。
export function footText(visible: number, total: number): string {
  return "显示 " + visible + " 项 · 共 " + total + " 项";
}

/** 表头 aria-sort 取值：原型按当前排序状态回填。 */
export function ariaSort(key: SortKey, state: FilterState): "ascending" | "descending" | "none" {
  if (state.sortKey !== key) return "none";
  return state.sortDir === 1 ? "ascending" : "descending";
}

/** 错误摘要最大字符数：空态说明保持一行可读，完整错误通过 title 提示查看。 */
export const ERROR_SUMMARY_MAX_CHARS = 96;

/** 压缩空白并截断错误信息，避免长 URL 或 JSON 撑破空态布局。 */
export function summarizeError(message: string): string {
  const normalized = message.replace(/\s+/g, " ").trim();
  return normalized.length > ERROR_SUMMARY_MAX_CHARS
    ? normalized.slice(0, ERROR_SUMMARY_MAX_CHARS) + "…"
    : normalized;
}
