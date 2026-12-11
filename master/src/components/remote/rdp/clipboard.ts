// RDP 文本剪贴板桥：本地 → 远端（Ctrl+V 读系统剪贴板推给远端再补按键）
// 与远端 → 本地（后端把远端剪贴板文本经 Tauri Channel 推来，这里写入系统剪贴板）。
// 只做文本：文件剪贴板要等协议层支持后再加，界面先不暴露。
//
// 为什么走 Tauri command 而不是 `navigator.clipboard`：
// canvas 上不会产生原生 copy / paste 文本，`navigator.clipboard.readText()` 在
// WebView 里又要求焦点与权限；系统剪贴板读写统一交给 Rust 侧 arboard，行为稳定。

/** 单次同步的文本上限（UTF-16 码元数，近似字节）：超过直接放弃，避免一条粘贴把 IPC 与协议写满。 */
const MAX_CLIPBOARD_CHARS = 1 << 20;

/** 推送被接受后到补发 Ctrl+V 的宽限（毫秒）：给远端走完 FormatList → FormatData 再粘贴。 */
const REMOTE_PASTE_GRACE_MS = 160;

/** 鼠标点击 / 焦点触发的自动同步最小间隔（毫秒），避免连续点击高频读取系统剪贴板。 */
const AUTO_SYNC_THROTTLE_MS = 400;

/** 回显抑制有效期（毫秒）：超过这个时间同文本仍按远端新复制的内容处理。 */
const ECHO_SUPPRESS_MS = 5_000;

/** 桥接方需要提供的动作；全部由调用方注入，模块自身不碰 Tauri。 */
export interface ClipboardBridgeHandlers {
  /** 把一条本地文本推给远端；resolve 表示后端已接受这条指令。 */
  pushText(text: string): Promise<void>;
  /** 让远端应用执行一次粘贴（补发 Ctrl+V 的按下与抬起）。 */
  pasteKeys(): void;
  /** 当前标签是否在前台：切走的标签不接管系统剪贴板。 */
  isActive(): boolean;
  /** 读操作系统剪贴板纯文本；没有文本时返回空串。 */
  readSystemText(): Promise<string>;
  /** 写操作系统剪贴板纯文本；其他本地程序随后可以直接粘贴。 */
  writeSystemText(text: string): Promise<void>;
  /** 粘贴中途取消/失败/卸载时的收尾回调：释放已吞掉的修饰键，避免 Ctrl 永久粘滞。 */
  onPasteCancel?: () => void;
}

/** 剪贴板桥句柄。 */
export interface ClipboardBridge {
  /** 处理一条远端回流文本：写入系统剪贴板；自己刚推出去的回显直接丢弃。 */
  acceptRemoteText(text: string): void;
  /** 主动同步本地剪贴板文本到远端（供窗口聚焦/点击/右键粘贴使用），有变化才通告。 */
  syncLocalClipboard(force?: boolean): Promise<boolean>;
  /** 本地按下 Ctrl+V 时调用：读系统剪贴板 → 如有变化先推给远端 → 补按键。 */
  requestLocalPaste(): Promise<void>;
  /** 清掉待触发的定时器与回显记录。 */
  dispose(): void;
}

/** 去掉协议层可能带上的尾 NUL；空串视为无内容。 */
function normalizeText(text: string): string {
  return text.replace(/\0+$/u, "");
}

/**
 * 给画面装上剪贴板桥。
 *
 * - 窗口获得焦点、切回前台或点击画布时自动调 `syncLocalClipboard()`，
 *   让远端右键粘贴、Shift+Insert、菜单粘贴和 Ctrl+V 一样可用。
 * - 本地 Ctrl+V 由调用方在按键处理里调 `requestLocalPaste()`。
 * - 远端回流文本由调用方转给 `acceptRemoteText()`。
 */
export function installClipboardBridge(handlers: ClipboardBridgeHandlers): ClipboardBridge {
  /** 最近一次推给远端的文本；远端原样通告回来时不再写本地剪贴板。 */
  let lastPushed: string | null = null;
  /** 最近一次已与远端对齐的文本（本地推过去或远端回流下来的）；防止重复通告与回声循环。 */
  let lastSyncedText: string | null = null;
  let lastSyncAt = 0;
  let syncInFlight: Promise<boolean> | null = null;
  let echoTimer: number | null = null;
  let pasteTimer: number | null = null;
  let pastePending = false;
  let disposed = false;

  const cancelPendingPaste = () => {
    if (!pastePending) return;
    pastePending = false;
    if (pasteTimer !== null) {
      window.clearTimeout(pasteTimer);
      pasteTimer = null;
    }
    handlers.onPasteCancel?.();
  };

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
      .then(() => {
        lastSyncedText = text;
        return true;
      })
      .catch((error: unknown) => {
        console.warn("RDP 剪贴板文本推送失败：", error);
        return false;
      });
  };

  /** 推完之后再补按键：顺序反了远端粘的是旧内容。 */
  const schedulePasteKeys = (delayMs: number) => {
    if (pasteTimer !== null) window.clearTimeout(pasteTimer);
    if (delayMs <= 0) {
      pasteTimer = null;
      pastePending = false;
      if (!disposed && handlers.isActive()) {
        handlers.pasteKeys();
      } else {
        handlers.onPasteCancel?.();
      }
      return;
    }
    pasteTimer = window.setTimeout(() => {
      pasteTimer = null;
      pastePending = false;
      if (!disposed && handlers.isActive()) {
        handlers.pasteKeys();
      } else {
        handlers.onPasteCancel?.();
      }
    }, delayMs);
  };

  const syncLocalClipboard = async (force = false): Promise<boolean> => {
    if (disposed || !handlers.isActive()) return false;
    const now = Date.now();
    if (!force && now - lastSyncAt < AUTO_SYNC_THROTTLE_MS) return false;
    if (syncInFlight !== null) return syncInFlight;
    lastSyncAt = now;
    const task = (async () => {
      let raw = "";
      try {
        raw = await handlers.readSystemText();
      } catch (error: unknown) {
        console.warn("RDP 读取系统剪贴板失败：", error);
        return false;
      }
      if (disposed || !handlers.isActive()) return false;
      const text = normalizeText(raw);
      if (text.length === 0 || text === lastSyncedText) return false;
      return pushLocal(text);
    })().finally(() => {
      if (syncInFlight === task) syncInFlight = null;
    });
    syncInFlight = task;
    return task;
  };

  return {
    syncLocalClipboard,
    async requestLocalPaste(): Promise<void> {
      if (disposed || !handlers.isActive()) {
        handlers.onPasteCancel?.();
        return;
      }
      pastePending = true;
      let raw = "";
      try {
        raw = await handlers.readSystemText();
      } catch (error: unknown) {
        console.warn("RDP 读取系统剪贴板失败：", error);
      }
      if (disposed || !handlers.isActive()) {
        cancelPendingPaste();
        return;
      }
      const text = normalizeText(raw);
      // 系统剪贴板没有文本或早已同步到远端：直接补发 Ctrl+V，不必再等宽限。
      if (text.length === 0) {
        schedulePasteKeys(0);
        return;
      }
      if (text === lastSyncedText) {
        schedulePasteKeys(0);
        return;
      }
      const pushed = await pushLocal(text);
      if (disposed || !handlers.isActive()) {
        cancelPendingPaste();
        return;
      }
      if (!pushed) {
        // 文本超长或推送失败：必须通知调用方清掉 pastePendingRef 并释放已吞修饰键。
        cancelPendingPaste();
        return;
      }
      schedulePasteKeys(REMOTE_PASTE_GRACE_MS);
    },
    acceptRemoteText(raw: string): void {
      if (disposed || !handlers.isActive()) return;
      const text = normalizeText(raw);
      if (text.length === 0) return;
      if (lastPushed !== null && text === lastPushed) {
        // 远端把刚推过去的内容又通告回来：本地剪贴板已经是它，不必再写一次。
        return;
      }
      // 同步记录为最新已对齐文本：下次窗口聚焦不会把刚写回本地的文本反向推回远端。
      lastSyncedText = text;
      void handlers.writeSystemText(text).catch((error: unknown) => {
        console.warn("RDP 写入系统剪贴板失败：", error);
      });
    },
    dispose(): void {
      disposed = true;
      if (echoTimer !== null) {
        window.clearTimeout(echoTimer);
        echoTimer = null;
      }
      cancelPendingPaste();
      lastPushed = null;
      lastSyncedText = null;
    },
  };
}
