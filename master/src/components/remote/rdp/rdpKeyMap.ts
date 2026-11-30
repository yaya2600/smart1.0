/**
 * RDP 键盘映射、IME 组合态放行与粘贴快捷键判定（WP-5.1 / W8）。
 *
 * 保持零 DOM / React 依赖，便于 `node --experimental-strip-types --test` 直接单测。
 */

/** 是否是粘贴要用到的物理修饰键（左/右 Ctrl、左/右 Cmd）。 */
export function isCtrlOrMetaCode(code: string): boolean {
  return (
    code === "ControlLeft" ||
    code === "ControlRight" ||
    code === "MetaLeft" ||
    code === "MetaRight"
  );
}

/** 是否是「本地剪贴板粘贴」组合键（Ctrl/Cmd + V，且不带 Alt/Shift）。 */
export function isLocalPasteShortcut(
  event: {
    ctrlKey: boolean;
    metaKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
  },
  code: string,
): boolean {
  if (!event.ctrlKey && !event.metaKey) return false;
  if (event.altKey || event.shiftKey) return false;
  return code === "KeyV";
}

/**
 * W8：判断是否处于 IME 组合输入态（`isComposing` 或 `key === "Process"` / keyCode 229）。
 * 组合输入期间绝不能对 keydown 调 `preventDefault()`，否则中文/日文输入法候选框会被直接吞掉。
 */
export function shouldPassThroughIme(event: {
  isComposing?: boolean;
  key: string;
  keyCode?: number;
}): boolean {
  return Boolean(event.isComposing) || event.key === "Process" || event.keyCode === 229;
}

const DIRECT_KEY_TO_CODE: Record<string, string> = {
  " ": "Space",
  Enter: "Enter",
  Tab: "Tab",
  Escape: "Escape",
  Backspace: "Backspace",
  ArrowUp: "ArrowUp",
  ArrowDown: "ArrowDown",
  ArrowLeft: "ArrowLeft",
  ArrowRight: "ArrowRight",
  Delete: "Delete",
  Insert: "Insert",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  CapsLock: "CapsLock",
  NumLock: "NumLock",
  ScrollLock: "ScrollLock",
  PrintScreen: "PrintScreen",
  Pause: "Pause",
  ContextMenu: "ContextMenu",
};

/**
 * 取键盘事件的 DOM code；拿到空串时用 key + location 反推（含导航键与 F1–F12，W8）。
 */
export function resolveDomKeyCode(event: {
  code: string;
  key: string;
  location: number;
}): string {
  if (event.code !== "") return event.code;
  const right = event.location === 2;
  switch (event.key) {
    case "Meta":
    case "OS":
    case "Win":
      return right ? "MetaRight" : "MetaLeft";
    case "Control":
      return right ? "ControlRight" : "ControlLeft";
    case "Shift":
      return right ? "ShiftRight" : "ShiftLeft";
    case "Alt":
      return right ? "AltRight" : "AltLeft";
    default:
      break;
  }
  const direct = DIRECT_KEY_TO_CODE[event.key];
  if (direct !== undefined) return direct;
  if (/^F([1-9]|1[0-2])$/u.test(event.key)) return event.key;
  if (/^[a-zA-Z]$/u.test(event.key)) return `Key${event.key.toUpperCase()}`;
  if (/^[0-9]$/u.test(event.key)) return `Digit${event.key}`;
  return "";
}
