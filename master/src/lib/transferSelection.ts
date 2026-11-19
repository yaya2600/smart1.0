//! 文件传输页的多选状态机。
//!
//! 为什么单独抽一个模块：表格多选看起来是「点一下加个勾」，实际有三条容易
//! 互相纠缠的规则——普通单击切换、Ctrl/Cmd 单击保留其它选区、Shift 单击选中
//! 一段连续区间。这三条规则混在 React 组件的 useState 里，既没法单测，也很容易
//! 在「先 Shift 再 Ctrl」这类组合操作下出现选区错乱。这里把它们做成纯函数，
//! 输入「当前选区 + 本次按键 + 可见行顺序」，输出「新选区」，规则一目了然。
//!
//! 运行测试：node --experimental-strip-types --test src/lib/transferSelection.test.ts

/** 一次表格点击的上下文。 */
export interface SelectionClick {
  /** 被点击行的稳定标识（本地栏用绝对路径，远端栏用远端路径）。 */
  key: string;
  /** 本次点击是否按住 Ctrl（macOS 上是 Cmd）。 */
  ctrl: boolean;
  /** 本次点击是否按住 Shift。 */
  shift: boolean;
}

/** 多选状态机的输入。 */
export interface SelectionInput {
  /** 当前已选中的 key 集合。 */
  selected: ReadonlySet<string>;
  /** 当前表格可见行的 key 顺序；Shift 区间选依赖这个顺序。 */
  visibleKeys: readonly string[];
  /** 上一次点击落在哪一行；Shift 区间选的起点。首次点击时可为 null。 */
  anchorKey: string | null;
  /** 本次点击的上下文。 */
  click: SelectionClick;
}

/** 多选状态机的输出。 */
export interface SelectionOutput {
  /** 新的已选中集合。 */
  selected: Set<string>;
  /** 新的锚点行；Ctrl 单击不移动锚点，其余情况都移动到被点击行。 */
  anchorKey: string | null;
}

/**
 * 计算一次点击之后的选区。
 *
 * 规则（按优先级）：
 * 1. Shift + 单击：选中「锚点到本行」的整段可见行；已选中的其它行保留。
 *    这正是文件管理器里「选一批连续文件」的手感。
 * 2. Ctrl/Cmd + 单击：只切换本行的选中状态，不影响其它行，也不移动锚点。
 * 3. 普通单击：清空其它选区，只选中本行（再点一次同一行则取消选中）。
 *
 * 边界情况：
 * - Shift 单击但锚点已不在可见行里（例如目录刷新过）：退化成普通单击，
 *   而不是选中空区间把用户选区清空。
 * - 目标 key 不在可见行里：直接返回原选区，避免把不存在的数据选进来。
 */
export function applySelectionClick(input: SelectionInput): SelectionOutput {
  const { selected, visibleKeys, anchorKey, click } = input;
  const { key, ctrl, shift } = click;

  // 目标行必须真实存在于当前表格，否则不动选区。
  if (!visibleKeys.includes(key)) {
    return { selected: new Set(selected), anchorKey };
  }

  // 规则 1：Shift 区间选。
  if (shift && anchorKey !== null && visibleKeys.includes(anchorKey)) {
    const anchorIndex = visibleKeys.indexOf(anchorKey);
    const targetIndex = visibleKeys.indexOf(key);
    const from = Math.min(anchorIndex, targetIndex);
    const to = Math.max(anchorIndex, targetIndex);
    const next = new Set(selected);
    for (let index = from; index <= to; index += 1) {
      next.add(visibleKeys[index]);
    }
    // Shift 选不移动锚点：用户可以连续按 Shift 点多个终点，逐段扩展选区。
    return { selected: next, anchorKey };
  }

  // 规则 2：Ctrl/Cmd 切换单行。
  if (ctrl) {
    const next = new Set(selected);
    if (next.has(key)) {
      next.delete(key);
    } else {
      next.add(key);
    }
    // 锚点保持不动，让后续 Shift 仍从最初那行开始扩展。
    return { selected: next, anchorKey: anchorKey ?? key };
  }

  // 规则 3：普通单击 = 只选这一行（再次点击取消）。
  if (selected.size === 1 && selected.has(key)) {
    return { selected: new Set<string>(), anchorKey: null };
  }
  return { selected: new Set([key]), anchorKey: key };
}

/** 判断某行是否处于选中状态。 */
export function isSelected(selected: ReadonlySet<string>, key: string): boolean {
  return selected.has(key);
}

/** 全选或全部取消：返回新的选区与锚点。 */
export function toggleSelectAll(
  selected: ReadonlySet<string>,
  visibleKeys: readonly string[],
): SelectionOutput {
  const allSelected = visibleKeys.length > 0 && visibleKeys.every((key) => selected.has(key));
  if (allSelected) {
    return { selected: new Set<string>(), anchorKey: null };
  }
  return { selected: new Set(visibleKeys), anchorKey: visibleKeys[0] ?? null };
}

/**
 * 从选区中剔除已不可见的行（目录刷新后调用），避免选中幽灵项。
 *
 * 一条硬规则：**没有剔除任何行时必须返回原来的集合引用**。
 * 调用方普遍把返回值直接写回 React state；若每次都新建 Set，即使内容完全
 * 相同也会触发一次重渲染，再叠加「渲染 → effect 回写 state → 再渲染」就会
 * 形成自激循环。文件页曾因此在没有在线会话时把 React 调度器整个占死：
 * 地址栏能变、页面一个节点都不更新（详见 docs/refactor/PLAN-V2-COMPLETE.md §11.27）。
 */
export function pruneSelection(
  selected: ReadonlySet<string>,
  visibleKeys: readonly string[],
): ReadonlySet<string> {
  const visible = new Set(visibleKeys);
  // 第一遍只数「不可见项」；全可见就直接复用原集合，连一次分配都省掉。
  let stale = 0;
  for (const key of selected) {
    if (!visible.has(key)) stale += 1;
  }
  if (stale === 0) return selected;
  const next = new Set<string>();
  for (const key of selected) {
    if (visible.has(key)) {
      next.add(key);
    }
  }
  return next;
}

/** 按「目录在前、文件在后」的展示顺序，从选区中挑出可传输的文件行。 */
export function selectableKeys(
  selected: ReadonlySet<string>,
  entries: readonly { key: string; isDir: boolean }[],
): string[] {
  const picked = new Set(selected);
  const files: string[] = [];
  const dirs: string[] = [];
  for (const entry of entries) {
    if (!picked.has(entry.key)) continue;
    // 目录不能作为传输对象：上传需要具体文件，下载同理。
    if (entry.isDir) {
      dirs.push(entry.key);
    } else {
      files.push(entry.key);
    }
  }
  // 目录排在后面只是为了在界面上提示用户「这些跳过了」，不参与实际传输。
  return [...files, ...dirs];
}
