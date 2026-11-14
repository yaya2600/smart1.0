// 首页概览的纯函数：面板脚文案、同步时间、表头 aria-sort、错误摘要。
// 不依赖 React，便于单测，也避免这些细节挤在主组件里。
import { formatRelative } from "../../../lib/sessionMapper";
import type { FilterState, SortKey } from "../../../lib/sessionFilter";

/** 面板脚汇总文案：原型格式「显示 N 个会话 · 共 M 个」。 */
// 数字直接拼中文，不做千分位：会话量级最多几千，分隔符反而干扰扫读。
export function footText(visible: number, total: number): string {
  return "显示 " + visible + " 个会话 · 共 " + total + " 个";
}

/** 把同步时间戳转成相对时间文案；时钟回拨时按 0 秒处理。 */
// 同步时间由 Date.now 计算，时钟回拨会得到负数，先钳到 0 再交给格式化。
export function relativeSyncText(lastSyncedAt: number): string {
  const seconds = Math.max(0, Math.floor((Date.now() - lastSyncedAt) / 1000));
  return formatRelative(seconds);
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

/**
 * 面板脚同步文案：加载中 / 失败 / 相对时间 / 从未同步四种状态。
 * 优先级与界面提示一致：进行中 > 失败 > 已有成功记录 > 空。
 */
// 四种状态互斥，函数内部按优先级短路返回，调用方无需自己判断顺序。
export function syncTextOf(
  loading: boolean,
  error: string | null,
  lastSyncedAt: number | null,
): string {
  if (loading) return "正在同步…";
  if (error) return "同步失败";
  if (lastSyncedAt) return "最后同步 " + relativeSyncText(lastSyncedAt);
  return "尚未同步";
}
