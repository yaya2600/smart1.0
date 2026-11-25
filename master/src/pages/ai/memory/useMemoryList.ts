//! 长期记忆的取数钩子：作用域分页、含已删除的历史合并、请求序号去竞态。
//!
//! 从页面里抽出来的原因：取数与历史合并占了原页面一百多行，
//! 放在一起会挤掉渲染结构；钩子只关心数据，不碰筛选 UI。

import { useCallback, useRef, useState } from "react";
import {
  MAX_MEMORY_LIST_LIMIT,
  historyMemories,
  listMemories,
  type MemoryEntry,
  type MemoryScope,
} from "../../../lib/memoryApi";
import { HISTORY_BATCH_SIZE, buildTargets, dedupe, errorText, type ScopeFilter } from "./memoryData";

/** 取数钩子对外暴露的状态与重载入口。 */
export interface MemoryListState {
  /** 当前筛选下已取到的条目（含已删除时会并进历史版本）。 */
  entries: MemoryEntry[];
  /** 首次加载中；决定整页骨架还是保留旧结果。 */
  loading: boolean;
  /** 已有结果时的刷新中。 */
  refreshing: boolean;
  /** 最近一次失败的说明；成功时清空。 */
  error: string | null;
  /** 按筛选条件重新取数。 */
  reload: (filter: ScopeFilter, scopeKey: string, withDeleted: boolean) => Promise<void>;
}

/** 长期记忆列表取数。 */
export function useMemoryList(): MemoryListState {
  const [entries, setEntries] = useState<MemoryEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 是否成功取过一次：区分首次骨架与后台刷新。
  const loadedRef = useRef(false);
  // 请求序号：迟到的旧回包不能覆盖新结果。
  const requestSeq = useRef(0);

  const reload = useCallback(async (filter: ScopeFilter, scopeKey: string, withDeleted: boolean) => {
    const seq = ++requestSeq.current;
    const targets = buildTargets(filter, scopeKey);
    if (targets.length === 0) {
      setEntries([]);
      setError(null);
      setLoading(false);
      setRefreshing(false);
      loadedRef.current = true;
      return;
    }

    if (loadedRef.current) setRefreshing(true);
    else setLoading(true);
    setError(null);

    try {
      const pages = await Promise.all(
        targets.map((target) => listMemories(target.scope, target.scopeKey, MAX_MEMORY_LIST_LIMIT)),
      );
      let merged = dedupe(pages.flat());

      if (withDeleted) {
        // 同作用域同标题只查一次；返回里包含被取代的旧值和墓碑。
        const uniqueTitles = new Map<string, MemoryEntry>();
        for (const entry of merged) {
          uniqueTitles.set(`${entry.scope}\u0000${entry.scope_key}\u0000${entry.title}`, entry);
        }
        const titleList = [...uniqueTitles.values()];
        const historyPages: MemoryEntry[] = [];
        for (let index = 0; index < titleList.length; index += HISTORY_BATCH_SIZE) {
          const batch = titleList.slice(index, index + HISTORY_BATCH_SIZE);
          const results = await Promise.all(
            batch.map((entry) =>
              historyMemories(
                entry.scope as MemoryScope,
                entry.scope_key,
                entry.title,
                MAX_MEMORY_LIST_LIMIT,
              ).catch(() => [] as MemoryEntry[]),
            ),
          );
          for (const page of results) historyPages.push(...page);
        }
        merged = dedupe([...merged, ...historyPages]);
      }

      if (requestSeq.current !== seq) return;
      setEntries(merged);
      loadedRef.current = true;
    } catch (caught) {
      if (requestSeq.current !== seq) return;
      setError(errorText(caught));
    } finally {
      if (requestSeq.current !== seq) return;
      setLoading(false);
      setRefreshing(false);
    }
  }, []);

  return { entries, loading, refreshing, error, reload };
}
