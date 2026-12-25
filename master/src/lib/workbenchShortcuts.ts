// 工作台键盘快捷键判定：Ctrl+Tab 循环切标签、Ctrl+W 关当前标签、Alt+1…9 直达标签。
// 纯函数放在 lib，组件只负责注册 window keydown 与执行动作，便于单测锁定边界。

/** 工作台标签类快捷键动作。 */
export type WorkbenchShortcutAction =
  | { kind: "cycle"; delta: 1 | -1 }
  | { kind: "select-index"; index: number }
  | { kind: "close-active" };

/** 一次 keydown 的最小上下文；与 DOM KeyboardEvent 解耦，便于纯函数单测。 */
export interface WorkbenchShortcutContext {
  /** 是否按 Ctrl */
  ctrlKey: boolean;
  /** 是否按 Shift */
  shiftKey: boolean;
  /** 是否按 Alt */
  altKey?: boolean;
  /** 是否按 Meta（macOS） */
  metaKey?: boolean;
  /** KeyboardEvent.key 原值 */
  key: string;
  /** 工作台是否打开可见 */
  dockOpen: boolean;
  /** 当前一级标签总数 */
  tabCount: number;
  /** 焦点元素标签名；缺省视为非表单 */
  targetTagName: string | null;
  /** 焦点元素是否 contentEditable */
  targetIsContentEditable: boolean;
  /** 焦点元素是否 SSH xterm 的隐藏输入框 */
  targetIsXtermTextarea: boolean;
}

/** Alt+数字直达只覆盖 1..9，与桌面软件习惯一致。 */
const MAX_DIRECT_TAB_INDEX = 9;

/** 判断焦点是否在可编辑控件里：此时快捷键必须让给输入与终端。 */
function isEditableTarget(ctx: WorkbenchShortcutContext): boolean {
  if (ctx.targetIsContentEditable || ctx.targetIsXtermTextarea) return true;
  const tag = ctx.targetTagName?.toUpperCase() ?? "";
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
}

/**
 * 把一次 keydown 映射为工作台标签快捷键动作；不匹配返回 null。
 *
 * 优先级：先判坞是否打开与焦点可编辑，再判 Alt+数字，最后判 Ctrl+Tab / Ctrl+W。
 * 不匹配时返回 null，调用方不得 preventDefault，避免劫持浏览器或终端按键。
 *
 * @param ctx 按键与焦点上下文
 */
export function matchWorkbenchShortcut(ctx: WorkbenchShortcutContext): WorkbenchShortcutAction | null {
  if (!ctx.dockOpen || ctx.tabCount <= 0) return null;
  if (isEditableTarget(ctx)) return null;
  if (ctx.altKey) {
    if (ctx.ctrlKey || ctx.metaKey || ctx.shiftKey) return null;
    if (!/^[1-9]$/.test(ctx.key)) return null;
    const index = Number(ctx.key) - 1;
    if (index >= MAX_DIRECT_TAB_INDEX || index >= ctx.tabCount) return null;
    return { kind: "select-index", index };
  }
  if (!ctx.ctrlKey || ctx.metaKey) return null;
  if (ctx.key === "Tab") {
    return { kind: "cycle", delta: ctx.shiftKey ? -1 : 1 };
  }
  if (!ctx.shiftKey && (ctx.key === "w" || ctx.key === "W")) {
    return { kind: "close-active" };
  }
  return null;
}

/**
 * 在当前标签键列表里按 delta 循环取下一个键。
 *
 * 当前键不在列表里时，向后取第一个、向前取最后一个，保证结果始终有效。
 *
 * @param keys 有序标签键列表
 * @param currentKey 当前选中键
 * @param delta 1 向后，-1 向前
 */
export function nextTabKey(
  keys: readonly string[],
  currentKey: string,
  delta: 1 | -1,
): string | null {
  if (keys.length === 0) return null;
  const currentIndex = keys.indexOf(currentKey);
  if (currentIndex < 0) {
    return delta > 0 ? keys[0] : keys[keys.length - 1];
  }
  const nextIndex = (currentIndex + delta + keys.length) % keys.length;
  return keys[nextIndex];
}
