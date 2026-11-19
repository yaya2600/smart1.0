//! 会话列表的多选状态 hook。
//!
//! 单击 / Ctrl 单击 / Shift 区间选的规则与文件传输页完全一致，直接复用
//! `transferSelection.ts` 的纯函数，避免两套表格出现不同手感。
//! 这里只负责把纯函数接到 React 状态上，并把两个易错点收口：
//! 1. 筛选或刷新后剔除已不可见的行，防止「选中了看不见的会话」；
//! 2. 批量操作只保留失败项，让用户能原地重试。

import { useCallback, useEffect, useRef, useState } from "react";
import { applySelectionClick, pruneSelection, toggleSelectAll } from "./transferSelection.ts";

/** 多选状态与操作。 */
export interface BatchSelection {
  /** 当前选中的会话 id 集合 */
  selected: ReadonlySet<string>;
  /** 单击某行：ctrl 为 true 时切换单行，shift 为 true 时按区间扩展 */
  toggleRow: (key: string, ctrl: boolean, shift: boolean) => void;
  /** 全选 / 全部取消当前可见行 */
  toggleAll: () => void;
  /** 清空选区 */
  clear: () => void;
  /** 只保留指定 id（批量操作后保留失败项） */
  retainOnly: (keys: ReadonlySet<string>) => void;
}

/**
 * 会话多选 hook。
 * @param visibleKeys 当前表格可见行的 id 顺序；Shift 区间选依赖它
 */
export function useBatchSelection(visibleKeys: readonly string[]): BatchSelection {
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  // 锚点放在 ref：点击事件里同步读取，不需要为了它额外触发一次渲染。
  const anchorRef = useRef<string | null>(null);

  // 可见行变化（切换页签、搜索、刷新）后剔除幽灵选中项。
  useEffect(() => {
    setSelected((prev) => {
      const next = pruneSelection(prev, visibleKeys);
      // 返回的是子集：数量相同即内容相同，直接复用旧对象避免无意义渲染。
      return next.size === prev.size ? prev : next;
    });
  }, [visibleKeys]);

  const toggleRow = useCallback(
    (key: string, ctrl: boolean, shift: boolean) => {
      setSelected((prev) => {
        const output = applySelectionClick({
          selected: prev,
          visibleKeys,
          anchorKey: anchorRef.current,
          click: { key, ctrl, shift },
        });
        anchorRef.current = output.anchorKey;
        return output.selected;
      });
    },
    [visibleKeys],
  );

  const toggleAll = useCallback(() => {
    setSelected((prev) => {
      const output = toggleSelectAll(prev, visibleKeys);
      anchorRef.current = output.anchorKey;
      return output.selected;
    });
  }, [visibleKeys]);

  const clear = useCallback(() => {
    anchorRef.current = null;
    setSelected(new Set());
  }, []);

  const retainOnly = useCallback((keys: ReadonlySet<string>) => {
    setSelected((prev) => {
      const next = new Set<string>();
      for (const key of prev) {
        if (keys.has(key)) next.add(key);
      }
      // 全部失败时锚点仍可保留；全部成功时清掉，避免下一次 Shift 从幽灵行开始。
      if (next.size === 0) anchorRef.current = null;
      return next;
    });
  }, []);

  return { selected, toggleRow, toggleAll, clear, retainOnly };
}
