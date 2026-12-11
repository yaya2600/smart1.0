// RDP 文本与文件剪贴板桥：
// - 本地 → 远端：聚焦/点击/Ctrl+V 读系统剪贴板（优先 CF_HDROP 文件列表，其次纯文本）推给远端；
// - 远端 → 本地：后端把远端文本或已暂存落盘的文件路径列表经 Tauri Channel 推来，写入系统剪贴板。
//
// 为什么走 Tauri command 而不是 `navigator.clipboard`：
// canvas 上不会产生原生 copy / paste 文本或文件，`navigator.clipboard` 在 WebView 里也不支持
// Windows `CF_HDROP` 文件剪贴板；统一交给 Rust 侧 `arboard` + `clipboard-win` 读写，行为稳定。

/** 单次同步的文本上限（UTF-16 码元数，近似字节）：超过直接放弃，避免一条粘贴把 IPC 与协议写满。 */
const MAX_CLIPBOARD_CHARS = 1 << 20;

/** 推送被接受后到补发 Ctrl+V 的宽限（毫秒）：给远端走完 FormatList → FormatData 再粘贴。 */
const REMOTE_PASTE_GRACE_MS = 160;

/** 鼠标点击 / 焦点触发的自动同步最小间隔（毫秒），避免连续点击高频读取系统剪贴板。 */
const AUTO_SYNC_THROTTLE_MS = 400;

/** 回显抑制有效期（毫秒）：超过这个时间同内容仍按远端新复制处理。 */
const ECHO_SUPPRESS_MS = 5_000;

/** 读取本机操作系统剪贴板的统一结果（与 Rust `SystemClipboardContent` 严格对应）。 */
export type SystemClipboardContent =
  | { kind: "empty" }
  | { kind: "text"; text: string }
  | { kind: "files"; paths: string[] };

/** 远端剪贴板经 Tauri Channel 回流的载荷（与 Rust `RdpClipboardPayload` 严格对应）。 */
export type RdpClipboardPayload =
  | { kind: "text"; text: string }
  | { kind: "files"; paths: string[] };

/** 桥接方需要提供的动作；全部由调用方注入，模块自身不碰 Tauri。 */
export interface ClipboardBridgeHandlers {
  /** 把一条本地文本推给远端；resolve 表示后端已接受这条指令。 */
  pushText(text: string): Promise<void>;
  /** 把本地文件路径列表推给远端；resolve 表示后端已接受这条指令。 */
  pushFiles(paths: string[]): Promise<void>;
  /** 让远端应用执行一次粘贴（补发 Ctrl+V 的按下与抬起）。 */
  pasteKeys(): void;
  /** 当前标签是否在前台：切走的标签不接管系统剪贴板。 */
  isActive(): boolean;
  /** 统一读操作系统剪贴板（优先文件列表，其次纯文本）。 */
  readSystemClipboard(): Promise<SystemClipboardContent>;
  /** 写操作系统剪贴板纯文本；其他本地程序随后可以直接粘贴。 */
  writeSystemText(text: string): Promise<void>;
  /** 写操作系统剪贴板文件列表（CF_HDROP）；本地资源管理器随后可以直接粘贴。 */
  writeSystemFiles(paths: string[]): Promise<void>;
  /** 远端文件写入本机剪贴板成功后的提示回调（可用于弹 Toast）。 */
  onRemoteFilesSynced?: (count: number) => void;
  /** 粘贴中途取消/失败/卸载时的收尾回调：释放已吞掉的修饰键，避免 Ctrl 永久粘滞。 */
  onPasteCancel?: () => void;
}

/** 剪贴板桥句柄。 */
export interface ClipboardBridge {
  /** 处理一条远端回流载荷（文本或文件列表）：写入系统剪贴板；刚推出去的回显直接丢弃。 */
  acceptRemotePayload(payload: RdpClipboardPayload): void;
  /** 主动同步本地剪贴板（文本或文件）到远端，有变化才通告。 */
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

/** 规范化文件路径列表，过滤空串。 */
function normalizePaths(paths: string[]): string[] {
  return paths.map((p) => p.trim()).filter((p) => p.length > 0);
}

/** 生成用于去重与回显抑制的内容指纹。 */
function signatureForText(text: string): string {
  return `T:${text}`;
}

function signatureForFiles(paths: string[]): string {
  return `F:${paths.join("\0")}`;
}

/**
 * 给画面装上双向文本与文件剪贴板桥。
 */
export function installClipboardBridge(handlers: ClipboardBridgeHandlers): ClipboardBridge {
  /** 最近一次推给远端的内容指纹；远端原样通告回来时不再写回本地剪贴板。 */
  let lastPushedSig: string | null = null;
  /** 最近一次已与远端对齐的内容指纹（本地推过去或远端回流下来）；防止重复通告与回声循环。 */
  let lastSyncedSig: string | null = null;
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
    lastPushedSig = null;
    echoTimer = null;
  };

  const markPushed = (sig: string) => {
    lastPushedSig = sig;
    if (echoTimer !== null) window.clearTimeout(echoTimer);
    echoTimer = window.setTimeout(clearEcho, ECHO_SUPPRESS_MS);
  };

  /** 把已读出的本地剪贴板内容推给远端；返回是否真的发出去了。 */
  const pushLocalContent = (content: SystemClipboardContent): Promise<boolean> => {
    if (content.kind === "files") {
      const paths = normalizePaths(content.paths);
      if (paths.length === 0) return Promise.resolve(false);
      const sig = signatureForFiles(paths);
      markPushed(sig);
      return handlers
        .pushFiles(paths)
        .then(() => {
          lastSyncedSig = sig;
          return true;
        })
        .catch((error: unknown) => {
          console.warn("RDP 文件剪贴板推送失败：", error);
          return false;
        });
    }
    if (content.kind === "text") {
      const text = normalizeText(content.text);
      if (text.length === 0) return Promise.resolve(false);
      if (text.length > MAX_CLIPBOARD_CHARS) {
        console.warn(`RDP 剪贴板文本过长（${text.length} 字符），本次不同步`);
        return Promise.resolve(false);
      }
      const sig = signatureForText(text);
      markPushed(sig);
      return handlers
        .pushText(text)
        .then(() => {
          lastSyncedSig = sig;
          return true;
        })
        .catch((error: unknown) => {
          console.warn("RDP 剪贴板文本推送失败：", error);
          return false;
        });
    }
    return Promise.resolve(false);
  };

  /** 从统一载荷提取规范指纹；空载荷返回 null。 */
  const contentSignature = (content: SystemClipboardContent): string | null => {
    if (content.kind === "files") {
      const paths = normalizePaths(content.paths);
      return paths.length > 0 ? signatureForFiles(paths) : null;
    }
    if (content.kind === "text") {
      const text = normalizeText(content.text);
      return text.length > 0 ? signatureForText(text) : null;
    }
    return null;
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
      let content: SystemClipboardContent = { kind: "empty" };
      try {
        content = await handlers.readSystemClipboard();
      } catch (error: unknown) {
        console.warn("RDP 读取系统剪贴板失败：", error);
        return false;
      }
      if (disposed || !handlers.isActive()) return false;
      const sig = contentSignature(content);
      if (sig === null || sig === lastSyncedSig) return false;
      return pushLocalContent(content);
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
      let content: SystemClipboardContent = { kind: "empty" };
      try {
        content = await handlers.readSystemClipboard();
      } catch (error: unknown) {
        console.warn("RDP 读取系统剪贴板失败：", error);
      }
      if (disposed || !handlers.isActive()) {
        cancelPendingPaste();
        return;
      }
      const sig = contentSignature(content);
      // 系统剪贴板为空或早已同步到远端：直接补发 Ctrl+V，不必再等宽限。
      if (sig === null || sig === lastSyncedSig) {
        schedulePasteKeys(0);
        return;
      }
      const pushed = await pushLocalContent(content);
      if (disposed || !handlers.isActive()) {
        cancelPendingPaste();
        return;
      }
      if (!pushed) {
        cancelPendingPaste();
        return;
      }
      schedulePasteKeys(REMOTE_PASTE_GRACE_MS);
    },
    acceptRemotePayload(payload: RdpClipboardPayload): void {
      if (disposed || !handlers.isActive()) return;
      if (payload.kind === "text") {
        const text = normalizeText(payload.text);
        if (text.length === 0) return;
        const sig = signatureForText(text);
        if (lastPushedSig !== null && sig === lastPushedSig) return;
        lastSyncedSig = sig;
        void handlers.writeSystemText(text).catch((error: unknown) => {
          console.warn("RDP 写入系统文本剪贴板失败：", error);
        });
        return;
      }
      if (payload.kind === "files") {
        const paths = normalizePaths(payload.paths);
        if (paths.length === 0) return;
        const sig = signatureForFiles(paths);
        if (lastPushedSig !== null && sig === lastPushedSig) return;
        lastSyncedSig = sig;
        void handlers
          .writeSystemFiles(paths)
          .then(() => {
            if (!disposed) handlers.onRemoteFilesSynced?.(paths.length);
          })
          .catch((error: unknown) => {
            console.warn("RDP 写入系统文件剪贴板失败：", error);
          });
      }
    },
    dispose(): void {
      disposed = true;
      if (echoTimer !== null) {
        window.clearTimeout(echoTimer);
        echoTimer = null;
      }
      cancelPendingPaste();
      lastPushedSig = null;
      lastSyncedSig = null;
    },
  };
}
