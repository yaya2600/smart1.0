//! 客户端分页 hook：给「一次性全量拉取」的表格用。
//!
//! 会话、监听器、载荷、操作员、文件目录、进程列表都是 hook 里已经拿到全量数组，
//! 再分页只是切片，不需要额外请求。凭证仓库与审计日志是服务端分页，
//! 继续用各自的 offset/limit，不要套这一层，否则会出现双分页。
//!
//! 两个关键行为：
//! 1. 列表变短时自动把 offset 收回最后一页（轮询后条数减少不会停在空页）；
//! 2. 修改每页条数时回到第一页，避免用旧 offset 跳到不存在的页码。

import { useCallback, useEffect, useMemo, useState } from "react";
import { DEFAULT_PAGE_SIZE, clampOffset, pageCountOf, slicePage } from "./pagerMath.ts";

/** 客户端分页状态与操作。 */
export interface ClientPager<T> {
  /** 每页条数 */
  limit: number;
  /** 当前跳过条数（已收敛到合法范围） */
  offset: number;
  /** 当前页码，从 1 开始 */
  page: number;
  /** 总页数，空列表为 1 */
  pageCount: number;
  /** 当前页数据 */
  slice: T[];
  /** 跳转到指定 offset；越界值会被收敛 */
  setOffset: (next: number) => void;
  /** 修改每页条数并回到第一页 */
  setLimit: (next: number) => void;
  /** 回到第一页（筛选、搜索、排序、切换目录后调用） */
  reset: () => void;
}

/**
 * 对全量列表做前端分页。
 * @param items 全量列表（引用变化时重新切片）
 * @param initialLimit 初始每页条数
 */
export function useClientPager<T>(
  items: readonly T[],
  initialLimit: number = DEFAULT_PAGE_SIZE,
): ClientPager<T> {
  const [limit, setLimitState] = useState(initialLimit);
  const [offset, setOffsetState] = useState(0);
  const total = items.length;

  // 列表被轮询刷新后可能变短：把越界 offset 收回末页，避免渲染空页。
  useEffect(() => {
    setOffsetState((current) => {
      const next = clampOffset(total, limit, current);
      return next === current ? current : next;
    });
  }, [total, limit]);

  const setOffset = useCallback(
    (next: number) => setOffsetState(clampOffset(total, limit, next)),
    [total, limit],
  );

  const setLimit = useCallback((next: number) => {
    setLimitState(next);
    setOffsetState(0);
  }, []);

  const reset = useCallback(() => setOffsetState(0), []);

  const safeOffset = clampOffset(total, limit, offset);
  const pageCount = pageCountOf(total, limit);
  const page = Math.min(
    pageCount,
    Math.floor(safeOffset / (limit > 0 ? limit : 1)) + 1,
  );
  const slice = useMemo(
    () => slicePage(items, limit, safeOffset),
    [items, limit, safeOffset],
  );

  return { limit, offset: safeOffset, page, pageCount, slice, setOffset, setLimit, reset };
}
