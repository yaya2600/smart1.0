// 勾选状态的纯函数集合：不改外部状态、不读时间、不碰 DOM。
//
// 抽出来的理由：勾选逻辑（全选/单条切换/提交前过滤）在弹窗里被三处调用，
// 混在组件里既不好读也不好测。这里全部做成纯函数，输入集合、输出新集合，
// 调用方负责 `setSelected`。
//
// 不变量：
// 1. 每个函数都返回**新**集合，绝不原地修改入参，避免 React 认为引用没变而不重渲染；
// 2. 下标越界不报错，直接原样返回——候选列表可能在异步窗口内被替换。

/** 全选时使用：把候选列表映射成「全部下标」集合。 */
export function allIndices(count: number): Set<number> {
  const next = new Set<number>();
  for (let index = 0; index < count; index += 1) {
    next.add(index);
  }
  return next;
}

/**
 * 全选 / 取消全选。
 *
 * 不接收当前集合：是否全选由「选中数 === 条数」直接决定，
 * 再传一份集合进来只会让调用方多算一次。
 *
 * @param count 候选总数
 * @param allSelected 调用方算好的「是否已全选」
 */
export function toggleAllIndices(count: number, allSelected: boolean): Set<number> {
  // 已全选就整体清空，否则补齐到 count 条；两种结果都交给 React 做引用比较。
  return allSelected ? new Set<number>() : allIndices(count);
}

/** 单条勾选切换；返回新集合，入参保持不变。 */
export function toggleIndex(selected: Set<number>, index: number): Set<number> {
  const next = new Set(selected);
  if (!next.delete(index)) {
    // delete 返回 false 说明原本没选中，这里补上；删除失败即「插入」语义。
    next.add(index);
  }
  return next;
}

/**
 * 取出真正要提交的条目：已勾选且标题、正文都不为空。
 *
 * 顺序沿用候选列表原顺序，方便操作员按界面顺序核对提交内容。
 */
export function chosenEntries<T extends { title: string; content: string }>(
  candidates: T[],
  selected: Set<number>,
  isSavable: (entry: T) => boolean,
): T[] {
  return candidates.filter((entry, index) => selected.has(index) && isSavable(entry));
}
