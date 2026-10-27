//! 分页纯函数：客户端表格与服务端分页条共用同一套页数/边界算法。
//!
//! 单独抽出来是为了能在 Node 里直接跑单测（不依赖 React），
//! 同时保证「凭证 / 审计」的 offset 分页与「会话 / 文件」的切片分页
//! 在页数、末页 offset 上算出完全一样的结果。

/** 可选每页条数：20 适合凭证与文件目录，50/100 适合审计日志快速翻页。 */
export const PAGE_SIZE_OPTIONS = [20, 50, 100] as const;

/** 默认每页条数：与 Pager 的首项保持一致。 */
export const DEFAULT_PAGE_SIZE = PAGE_SIZE_OPTIONS[0];

/**
 * 计算总页数；空列表也保留 1 页，避免界面出现「第 1 / 0 页」。
 * @param total 总条数
 * @param limit 每页条数
 */
export function pageCountOf(total: number, limit: number): number {
  // limit 为 0 属于调用方错误；这里兜底成 1，避免除零产生 Infinity。
  const size = limit > 0 ? limit : 1;
  return Math.max(1, Math.ceil(Math.max(0, total) / size));
}

/**
 * 把 offset 收敛到 [0, 末页起点]，用于列表变短后回收越界页码。
 * @param total 总条数
 * @param limit 每页条数
 * @param offset 期望的跳过条数
 */
export function clampOffset(total: number, limit: number, offset: number): number {
  const pages = pageCountOf(total, limit);
  const size = limit > 0 ? limit : 1;
  const lastOffset = (pages - 1) * size;
  return Math.min(Math.max(0, offset), lastOffset);
}

/**
 * 取当前页切片。
 * @param items 全量列表
 * @param limit 每页条数
 * @param offset 跳过条数
 */
export function slicePage<T>(items: readonly T[], limit: number, offset: number): T[] {
  const safeOffset = clampOffset(items.length, limit, offset);
  const size = limit > 0 ? limit : 1;
  return items.slice(safeOffset, safeOffset + size);
}
