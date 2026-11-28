// RDP 文本剪贴板桥：本地 → 远端（Ctrl+V 把系统剪贴板文本推上去，再补发按键）
// 与远端 → 本地（后端把远端剪贴板文本经 Tauri Channel 推来，这里写入系统剪贴板）。
// 只做文本：文件剪贴板要等协议层支持后再加，界面先不暴露。
//
// 为什么不用 `navigator.clipboard.readText()`：读系统剪贴板需要权限弹窗或用户手势，
// 而 `paste` 事件的 `clipboardData` 在按键上下文里是同步可用的，无需授权。

/** 单次同步的文本上限（UTF-16 码元数，近似字节）：超过直接放弃，避免一条粘贴把 IPC 与协议写满。 */
const MAX_CLIPBOARD_CHARS = 1 << 20;

/** 推送被接受后到补发 Ctrl+V 的宽限（毫秒）：给远端走完 FormatList → FormatData 再粘贴。 */
const REMOTE_PASTE_GRACE_MS = 120;

/** 回显抑制有效期（毫秒）：超过这个时间同文本仍按远端新复制的内容处理。 */
const ECHO_SUPPRESS_MS = 5_000;

/** 复制/剪切时判定「这是本页输入框内操作」的选择器；命中则不接管，避免抢走应用自带的复制。 */
const EDITABLE_SELECTOR = "input, textarea, [contenteditable='true']";

/** 兜底复制用的临时 textarea 标记属性；每次用完立即移除。 */
const FALLBACK_TEXTAREA_FLAG = "data-rdp-clipboard-fallback";

/** 桥接方需要提供的动作；全部由调用方注入，模块自身不碰 Tauri。 */
export interface ClipboardBridgeHandlers {
  /** 把一条本地文本推给远端；resolve 表示后端已接受这条指令。 */
  pushText(text: string): Promise<void>;
  /** 让远端应用执行一次粘贴（补发 Ctrl+V 的按下与抬起）。 */
  pasteKeys(): void;
  /** 当前标签是否在前台：切走的标签不接管系统剪贴板。 */
  isActive(): boolean;
}

/** 剪贴板桥句柄。 */
export interface ClipboardBridge {
  /** 处理一条远端回流文本：写入系统剪贴板；自己刚推出去的回显直接丢弃。 */
  acceptRemoteText(text: string): void;
  /** 卸载监听并清掉待触发的定时器。 */
  dispose(): void;
}

/** 去掉协议层可能带上的尾 NUL；空串视为无内容。 */
function normalizeText(text: string): string {
  return text.replace(/\0+$/u, "");
}

/** 取当前选区文本；落在输入框内的选区不接管（那是本页复制）。 */
function selectedText(): string {
  const selection = window.getSelection();
  if (selection === null || selection.isCollapsed) return "";
  const text = selection.toString();
  if (text.length === 0) return "";
  const anchor = selection.anchorNode;
  const element =
    anchor === null
      ? null
      : anchor.nodeType === Node.ELEMENT_NODE
        ? (anchor as Element)
        : anchor.parentElement;
  if (element !== null && element.closest(EDITABLE_SELECTOR) !== null) return "";
  return text;
}

/**
 * 写入系统剪贴板。
 *
 * 优先用异步剪贴板 API；被权限策略拒绝时回落到隐藏 textarea + `execCommand`，
 * 这条路不需要授权，但只能在用户手势上下文里用。
 */
async function writeSystemClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard !== undefined) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // 授权被拒或窗口未获得焦点，改走兜底。
  }

  const textarea = document.createElement("textarea");
  textarea.setAttribute(FALLBACK_TEXTAREA_FLAG, "");
  textarea.value = text;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.left = "-9999px";
  textarea.style.top = "0";
  textarea.style.opacity = "0";
  document.body.appendChild(textarea);
  textarea.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch {
    copied = false;
  }
  textarea.remove();
  return copied;
}

/**
 * 给画面容器装上剪贴板桥。
 *
 * - `paste`：读 `clipboardData` 文本 → 推给远端 → 补发 Ctrl+V。
 * - `copy` / `cut`：把非输入框选区同步给远端（浏览器默认复制照旧发生）。
 * - 远端回流文本由调用方转给 `acceptRemoteText`。
 */
export function installClipboardBridge(
  host: HTMLElement,
  handlers: ClipboardBridgeHandlers,
): ClipboardBridge {
  /** 最近一次推给远端的文本；远端原样通告回来时不再写本地剪贴板。 */
  let lastPushed: string | null = null;
  let echoTimer: number | null = null;
  let pasteTimer: number | null = null;

  const clearEcho = () => {
    lastPushed = null;
    echoTimer = null;
  };

  const markPushed = (text: string) => {
    lastPushed = text;
    if (echoTimer !== null) window.clearTimeout(echoTimer);
    echoTimer = window.setTimeout(clearEcho, ECHO_SUPPRESS_MS);
  };

  /** 推一条文本给远端；返回是否真的发出去了。 */
  const pushLocal = (raw: string): Promise<boolean> => {
    const text = normalizeText(raw);
    if (text.length === 0) return Promise.resolve(false);
    if (text.length > MAX_CLIPBOARD_CHARS) {
      console.warn(`RDP 剪贴板文本过长（${text.length} 字符），本次不同步`);
      return Promise.resolve(false);
    }
    markPushed(text);
    return handlers
      .pushText(text)
      .then(() => true)
      .catch((error: unknown) => {
        console.warn("RDP 剪贴板文本推送失败：", error);
        return false;
      });
  };

  /** 推完之后再补按键：顺序反了远端粘的是旧内容。 */
  const schedulePasteKeys = () => {
    if (pasteTimer !== null) window.clearTimeout(pasteTimer);
    pasteTimer = window.setTimeout(() => {
      pasteTimer = null;
      if (handlers.isActive()) handlers.pasteKeys();
    }, REMOTE_PASTE_GRACE_MS);
  };

  const handlePaste = (event: ClipboardEvent) => {
    if (!handlers.isActive()) return;
    const text = event.clipboardData?.getData("text/plain") ?? "";
    if (normalizeText(text).length === 0) return;
    // 画布没有可编辑区域，本地默认插入没有意义；拦掉还能避免焦点跳走。
    event.preventDefault();
    void pushLocal(text).then((pushed) => {
      if (pushed) schedulePasteKeys();
    });
  };

  const handleCopy = (event: ClipboardEvent) => {
    if (!handlers.isActive()) return;
    const text = selectedText();
    if (text.length === 0) return;
    // 不 preventDefault：本地也要留一份，应用内复制粘贴照常工作。
    void pushLocal(text);
    event.clipboardData?.setData("text/plain", text);
  };

  host.addEventListener("paste", handlePaste);
  document.addEventListener("copy", handleCopy);

  return {
    acceptRemoteText(raw: string): void {
      const text = normalizeText(raw);
      if (text.length === 0) return;
      if (lastPushed !== null && text === lastPushed) {
        // 远端把刚推过去的内容又通告回来：本地剪贴板已经是它，不必再写一次。
        return;
      }
      void writeSystemClipboard(text).then((ok) => {
        if (!ok) console.warn("RDP 剪贴板写入系统剪贴板失败：浏览器拒绝了写入权限");
      });
    },
    dispose(): void {
      host.removeEventListener("paste", handlePaste);
      document.removeEventListener("copy", handleCopy);
      if (echoTimer !== null) {
        window.clearTimeout(echoTimer);
        echoTimer = null;
      }
      if (pasteTimer !== null) {
        window.clearTimeout(pasteTimer);
        pasteTimer = null;
      }
      lastPushed = null;
    },
  };
}