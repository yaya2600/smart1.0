//! 统一双栏文件浏览器的排序 / 筛选纯函数（Agent FS 与 SFTP 共用同一口径）。
//!
//! 口径：目录始终排在文件之前；名称按自然序比较（数字段按数值），
//! 大小与修改时间按字段升降序；筛选只按名称大小写不敏感包含匹配。

import type { EntryView, SortDir, SortKey, SortState } from "./types.ts";

/** 名称自然序比较器：`file2` 排在 `file10` 之前，忽略大小写。 */
function compareName(left: string, right: string): number {
  return left.localeCompare(right, undefined, { numeric: true, sensitivity: "base" });
}

/** 点击表头后的下一排序状态：同列切换升降序，换列回到升序。 */
export function nextSortState(prev: SortState, key: SortKey): SortState {
  return prev.key === key ? { key, dir: prev.dir === "asc" ? "desc" : "asc" } : { key, dir: "asc" };
}

/** 通用排序 + 关键词筛选。 */
export function sortAndFilter<T extends { name: string; isDir: boolean }>(
  items: readonly T[],
  view: Pick<EntryView<T>, "size" | "modified">,
  filter: string,
  sortKey: SortKey,
  sortDir: SortDir,
): T[] {
  const needle = filter.trim().toLowerCase();
  const filtered = needle ? items.filter((item) => item.name.toLowerCase().includes(needle)) : [...items];
  const factor = sortDir === "asc" ? 1 : -1;
  return filtered.sort((left, right) => {
    if (left.isDir !== right.isDir) return left.isDir ? -1 : 1;
    let cmp = 0;
    if (sortKey === "name") {
      cmp = compareName(left.name, right.name);
    } else if (sortKey === "size") {
      cmp = view.size(left) - view.size(right);
    } else {
      cmp = view.modified(left) - view.modified(right);
    }
    return cmp * factor;
  });
}
