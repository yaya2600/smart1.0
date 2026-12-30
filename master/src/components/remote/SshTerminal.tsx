// SSH 终端：xterm 负责渲染，Tauri Channel 实时推送原始字节流，输入直传 UTF-8，PTY 尺寸随容器回传。
// WP-3.1：支持选中复制 / 右键粘贴、Ctrl+Shift+C/V/F 终端搜索、Ctrl+=/−/0 字号缩放与 URL 链接点击复制。
// 页面铁律：只经 Tauri command / Channel 与后端通信，不出现 fetch / XHR / WebSocket。
import { useCallback, useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Terminal, type ILink, type ITheme } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { ChevronDown, ChevronUp, RotateCw, X } from "lucide-react";
import "@xterm/xterm/css/xterm.css";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { useToast } from "../ui/toast";
import { CMD } from "../../lib/commands";
import { remoteApi, type RemoteSessionState } from "../../lib/remoteApi";
import { THEME_CHANGE_EVENT } from "../../lib/theme";
import { REMOTE_THUMB_REFRESH_MS, encodeTerminalThumbnail, saveRemoteThumbnail } from "../../lib/remoteThumbnails";
import {
  buildReconnectCarryover,
  sshReconnectKey,
  stashSshScrollback,
  takeSshScrollback,
} from "../../lib/sshReconnect";
import {
  DEFAULT_SSH_FONT_SIZE,
  findTerminalMatches,
  findWebLinksInLine,
  stepMatchIndex,
  stepSshFontSize,
  type TerminalMatch,
} from "../../lib/sshTerminalInteraction";
import { canMeasureTerminalHost, TerminalSizeTracker } from "./sshTerminalSize";

/** 回滚缓冲行数：够看清最近输出，又不至于让内存随长会话无限增长。 */
const SCROLLBACK_LINES = 5000;
/** 取不到 --mono 时的兜底字体：只是为了 xterm 的 canvas 字体解析不失败，不引入新色板。 */
const FALLBACK_FONT_FAMILY = "monospace";

/** 读取系统剪贴板文本：优先走原生 Tauri 命令避免 WebView 权限弹窗，失败再回落浏览器 API。 */
async function readClipboardText(): Promise<string> {
  try {
    const text = await invoke<string | null>(CMD.systemClipboardReadText);
    return typeof text === "string" ? text : "";
  } catch {
    try {
      return await navigator.clipboard.readText();
    } catch {
      return "";
    }
  }
}

/** 写入系统剪贴板文本：优先走原生 Tauri 命令，失败再回落浏览器 API。 */
async function writeClipboardText(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    await invoke<void>(CMD.systemClipboardWriteText, { text });
    return true;
  } catch {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }
}

/**
 * 从容器上读设计 token 组装 xterm 主题。
 * 缺失的变量留 undefined，交给 xterm 默认值；不在组件里另抄一套色值。
 */
function readTheme(style: CSSStyleDeclaration): ITheme {
  const token = (name: string) => style.getPropertyValue(name).trim() || undefined;
  // SSH 终端固定使用 Windows PowerShell 经典深蓝，浅/深色主题下都保持同一观感。
  return {
    background: token("--ssh-term-bg"),
    foreground: token("--ssh-term-fg"),
    cursor: token("--ssh-term-cursor"),
    cursorAccent: token("--ssh-term-bg"),
    selectionBackground: token("--ssh-term-selection"),
  };
}

/** 读取 xterm 当前活动缓冲区全部文本行，供终端内搜索使用。 */
function collectBufferLines(term: Terminal): string[] {
  const buf = term.buffer.active;
  const lines: string[] = [];
  for (let i = 0; i < buf.length; i += 1) {
    lines.push(buf.getLine(i)?.translateToString(true) ?? "");
  }
  return lines;
}

/** 读取终端缓冲区末尾若干非空行，用于生成连接缩略图。 */
function collectRecentBufferLines(term: Terminal, maxLines = 24): string[] {
  const buf = term.buffer.active;
  const lines: string[] = [];
  const start = Math.max(0, buf.length - maxLines * 2);
  for (let i = start; i < buf.length; i += 1) {
    const text = (buf.getLine(i)?.translateToString(true) ?? "").trimEnd();
    if (text.trim().length > 0) lines.push(text);
  }
  return lines.slice(-maxLines);
}

export interface SshTerminalProps {
  /** 后端会话 id；变化时重建终端并重新挂接推送通道 */
  sessionId: number;
  /** 所在标签是否可见；切回可见时自动聚焦并补做一次尺寸适配，后台仍持续接收推送不丢缓冲 */
  active?: boolean;
  /** 后端会话状态；failed/closed 时同步展示断线横幅 */
  sessionState?: RemoteSessionState;
  /** 目标主机（用于重连回滚暂存与恢复） */
  host?: string;
  /** 目标端口（用于重连回滚暂存与恢复） */
  port?: number;
  /** 是否正在发起重连 */
  reconnecting?: boolean;
  /** 点击「重新连接」时的回调 */
  onReconnect?: () => void;
  /** 连接缩略图持久化键（protocol://host:port）；缺省时不保存缩略图 */
  thumbKey?: string;
}

/**
 * SSH 终端视图。
 */
export function SshTerminal({
  sessionId,
  active = true,
  sessionState,
  host,
  port,
  reconnecting = false,
  onReconnect,
  thumbKey,
}: SshTerminalProps) {
  const showToast = useToast();
  const hostRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitAndReportRef = useRef<(() => void) | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const attachWarnedRef = useRef(false);
  const writeWarnedRef = useRef(false);
  const activeRef = useRef(active);
  activeRef.current = active;
  const searchOpenRef = useRef(false);
  const toastRef = useRef(showToast);
  toastRef.current = showToast;
  const endpointKey = host && port ? sshReconnectKey(host, port) : "";

  const [fontSize, setFontSize] = useState(DEFAULT_SSH_FONT_SIZE);
  const [searchOpen, setSearchOpen] = useState(false);
  searchOpenRef.current = searchOpen;
  const [searchQuery, setSearchQuery] = useState("");
  const [matchCursor, setMatchCursor] = useState(-1);
  const [matchTotal, setMatchTotal] = useState(0);
  const [streamEnded, setStreamEnded] = useState(false);
  const matchesRef = useRef<TerminalMatch[]>([]);
  const disconnected = streamEnded || sessionState === "failed" || sessionState === "closed";

  // 连接期间把终端最近输出渲染成缩略图保存：首批输出到达后立即存一次，
  // 之后每 300 秒刷新一次；切走标签或卸载前补存最后一张。
  const lastThumbAtRef = useRef(0);
  const scheduleThumbRef = useRef<(() => void) | null>(null);
  const captureThumbnail = useCallback(() => {
    if (!thumbKey) return;
    const term = termRef.current;
    if (!term) return;
    const lines = collectRecentBufferLines(term);
    if (lines.length === 0) return;
    const header = host ? (port ? `${host}:${port}` : host) : "SSH";
    const dataUrl = encodeTerminalThumbnail(lines, `SSH · ${header}`);
    if (dataUrl) {
      lastThumbAtRef.current = Date.now();
      void saveRemoteThumbnail(thumbKey, dataUrl);
    }
  }, [host, port, thumbKey]);
  const scheduleThumbnail = useCallback(() => {
    if (!thumbKey) return;
    if (Date.now() - lastThumbAtRef.current < 1_000) return;
    lastThumbAtRef.current = Date.now();
    window.setTimeout(captureThumbnail, 150);
  }, [captureThumbnail, thumbKey]);
  useEffect(() => {
    scheduleThumbRef.current = scheduleThumbnail;
    return () => {
      scheduleThumbRef.current = null;
    };
  }, [scheduleThumbnail]);

  useEffect(() => {
    if (!thumbKey || !active || sessionState === "connecting" || disconnected) return;
    const first = setTimeout(captureThumbnail, 800);
    const timer = setInterval(captureThumbnail, REMOTE_THUMB_REFRESH_MS);
    return () => {
      clearTimeout(first);
      clearInterval(timer);
      captureThumbnail();
    };
  }, [active, captureThumbnail, disconnected, sessionState, thumbKey]);

  const applyFontSize = useCallback((delta: number) => {
    setFontSize((prev) => stepSshFontSize(prev, delta));
  }, []);

  const focusMatch = useCallback((matches: TerminalMatch[], index: number) => {
    const term = termRef.current;
    if (!term || index < 0 || index >= matches.length) return;
    const hit = matches[index];
    term.scrollToLine(Math.max(0, hit.row - 2));
    term.select(hit.col, hit.row, hit.length);
  }, []);

  const runSearch = useCallback(
    (query: string, direction: "next" | "prev" | "reset") => {
      const term = termRef.current;
      if (!term) return;
      const hits = findTerminalMatches(collectBufferLines(term), query);
      matchesRef.current = hits;
      setMatchTotal(hits.length);
      if (hits.length === 0) {
        setMatchCursor(-1);
        return;
      }
      const nextIdx =
        direction === "reset" ? 0 : stepMatchIndex(hits.length, matchCursor, direction);
      setMatchCursor(nextIdx);
      focusMatch(hits, nextIdx);
    },
    [focusMatch, matchCursor],
  );

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
    termRef.current?.focus();
  }, []);

  // 字号变化时同步到 xterm 并立即重算 PTY 行列，保证远端排版不错位。
  useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    if (term.options.fontSize !== fontSize) {
      term.options.fontSize = fontSize;
      fitAndReportRef.current?.();
    }
  }, [fontSize]);

  // 主题切换时重新从容器 token 读取 xterm 配色，避免终端停留在旧肤色。
  useEffect(() => {
    const syncTheme = () => {
      const host = hostRef.current;
      const term = termRef.current;
      if (!host || !term) return;
      term.options.theme = readTheme(getComputedStyle(host));
    };
    window.addEventListener(THEME_CHANGE_EVENT, syncTheme);
    return () => window.removeEventListener(THEME_CHANGE_EVENT, syncTheme);
  }, []);

  // 搜索栏打开时自动聚焦输入框并选中旧关键词。
  useEffect(() => {
    if (!searchOpen) return;
    const input = searchInputRef.current;
    if (input) {
      input.focus();
      input.select();
    }
  }, [searchOpen]);

  // 终端与推送通道生命周期只跟 sessionId 走：切标签不重建、不断流，切回来即可看到最新输出与光标。
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    let disposed = false;
    attachWarnedRef.current = false;
    writeWarnedRef.current = false;
    setStreamEnded(false);

    const style = getComputedStyle(host);
    const fontFamily = style.getPropertyValue("--mono").trim() || FALLBACK_FONT_FAMILY;
    const term = new Terminal({
      fontSize: DEFAULT_SSH_FONT_SIZE,
      fontFamily,
      scrollback: SCROLLBACK_LINES,
      cursorBlink: true,
      // 远端 PTY 自己会发 \r\n；这里再转换会把 ncurses 界面搅乱。
      convertEol: false,
      theme: readTheme(style),
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    termRef.current = term;

    // 重连平滑接管（WP-3.2）：若存在上一条同主机断线终端暂存的回滚，先回放再挂新推流。
    if (endpointKey) {
      const carryover = takeSshScrollback(endpointKey);
      if (carryover) {
        term.write(carryover);
      }
    }

    const sizeTracker = new TerminalSizeTracker();
    const reportSize = () => {
      if (disposed) return;
      const rows = term.rows;
      const cols = term.cols;
      if (!sizeTracker.beginReport(rows, cols)) return;
      void remoteApi.sshResize(sessionId, rows, cols).catch(() => {
        // 失败时回滚去重槽位（W15），确保会话就绪或下次缩放时自动重报。
        sizeTracker.rollbackFailure(rows, cols);
      });
    };

    const fitAndReport = () => {
      if (disposed) return;
      // 隐藏标签首次挂载时容器是 0×0，绝不把 xterm 默认 24×80 假尺寸发给 sshd（W15）。
      if (!canMeasureTerminalHost(host.clientWidth, host.clientHeight)) return;
      try {
        fit.fit();
      } catch {
        // 极端布局瞬间 fit 可能抛错；吞掉等下一次观察，不能因此拆掉终端。
        return;
      }
      reportSize();
    };
    fitAndReportRef.current = fitAndReport;

    const pasteClipboard = () => {
      void readClipboardText().then((text) => {
        if (disposed || text.length === 0) return;
        void remoteApi.sshWriteUtf8(sessionId, text).catch(() => {});
      });
    };

    const copySelection = () => {
      const selected = term.getSelection();
      if (!selected) return false;
      void writeClipboardText(selected);
      return true;
    };

    // URL 链接识别：悬停高亮，点击复制链接到剪贴板，不隐式弹外部浏览器。
    const linkProvider = term.registerLinkProvider({
      provideLinks(bufferLineNumber, callback) {
        const line = term.buffer.active.getLine(bufferLineNumber - 1)?.translateToString(true);
        if (!line) {
          callback(undefined);
          return;
        }
        const found = findWebLinksInLine(line);
        if (found.length === 0) {
          callback(undefined);
          return;
        }
        const links: ILink[] = found.map((item) => ({
          text: item.text,
          range: {
            start: { x: item.startCol, y: bufferLineNumber },
            end: { x: item.endCol, y: bufferLineNumber },
          },
          activate: () => {
            void writeClipboardText(item.text).then((ok) => {
              if (ok) toastRef.current("已复制链接到剪贴板", "info");
            });
          },
        }));
        callback(links);
      },
    });

    // 快捷键拦截：Ctrl+Shift+C/V/F 与 Ctrl+=/−/0 留给终端本地交互，不透传成控制字符。
    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown") return true;
      const key = event.key.toLowerCase();
      if (event.ctrlKey && event.shiftKey && !event.altKey && !event.metaKey) {
        if (key === "c") {
          event.preventDefault();
          copySelection();
          return false;
        }
        if (key === "v") {
          event.preventDefault();
          pasteClipboard();
          return false;
        }
        if (key === "f") {
          event.preventDefault();
          event.stopPropagation();
          setSearchOpen(true);
          return false;
        }
      }
      if (event.ctrlKey && !event.shiftKey && !event.altKey && !event.metaKey) {
        if (key === "=" || key === "+") {
          event.preventDefault();
          applyFontSize(1);
          return false;
        }
        if (key === "-") {
          event.preventDefault();
          applyFontSize(-1);
          return false;
        }
        if (key === "0") {
          event.preventDefault();
          applyFontSize(0);
          return false;
        }
      }
      return true;
    });

    // 选中即复制（鼠标松开且有选区）与右键行为（有选区复制并清除，无选区直接粘贴）。
    const onMouseUp = () => {
      if (term.hasSelection()) {
        copySelection();
      }
    };
    const onContextMenu = (event: MouseEvent) => {
      event.preventDefault();
      if (term.hasSelection()) {
        copySelection();
        term.clearSelection();
      } else {
        pasteClipboard();
      }
    };
    host.addEventListener("mouseup", onMouseUp);
    host.addEventListener("contextmenu", onContextMenu);

    fitAndReport();

    const observer = new ResizeObserver(fitAndReport);
    observer.observe(host);

    const inputSub = term.onData((data) => {
      if (disposed || data.length === 0) return;
      void remoteApi.sshWriteUtf8(sessionId, data).catch((error: unknown) => {
        if (!writeWarnedRef.current) {
          writeWarnedRef.current = true;
          console.warn("SSH 写入失败，本节会话后续失败将静默：", error);
        }
      });
    });

    // 原始字节推送通道放到下方独立 effect：必须等 sessionState 离开 connecting 才挂接，
    // 否则 core.remote.allocate 刚推来 connecting 时 PTY 还在 TCP/SSH 握手，
    // remote_ssh_attach 会撞上「会话不存在」并永久置为已断开。
    return () => {
      disposed = true;
      fitAndReportRef.current = null;
      host.removeEventListener("mouseup", onMouseUp);
      host.removeEventListener("contextmenu", onContextMenu);
      linkProvider.dispose();
      inputSub.dispose();
      observer.disconnect();
      termRef.current = null;
      term.dispose();
    };
  }, [applyFontSize, endpointKey, sessionId]);

  // SSH PTY 实时输出推送通道：等后端会话进入 ready（或外部未传 sessionState）后再挂接；
  // connecting 期间不调用 remote_ssh_attach，避免握手在途时误判断线。
  useEffect(() => {
    if (sessionState === "connecting") {
      setStreamEnded(false);
      return;
    }
    if (sessionState === "failed" || sessionState === "closed") {
      return;
    }

    let cancelled = false;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    let activeChannel: Channel<ArrayBuffer> | null = null;
    attachWarnedRef.current = false;
    setStreamEnded(false);

    const attach = (attempt: number) => {
      if (cancelled) return;
      const channel = new Channel<ArrayBuffer>();
      activeChannel = channel;
      channel.onmessage = (buffer) => {
        if (cancelled) return;
        try {
          const bytes = new Uint8Array(buffer);
          if (bytes.byteLength === 0) {
            setStreamEnded(true);
            return;
          }
          termRef.current?.write(bytes, () => {
            if (activeRef.current) scheduleThumbRef.current?.();
          });
        } catch (error: unknown) {
          // 绝不让异常逃出 Channel.onmessage，避免冻住 Tauri 通道序号。
          console.warn("SSH 输出块写入 xterm 失败，已跳过：", error);
        }
      };

      void invoke<void>(CMD.remoteSshAttach, {
        sessionId,
        fromCursor: 0,
        onOutput: channel,
      })
        .then(() => {
          if (cancelled) return;
          // 通道挂接成功后立即同步一次真实终端行列，纠正握手期间可能跳过的 resize。
          fitAndReportRef.current?.();
          if (activeRef.current && !searchOpenRef.current) {
            termRef.current?.focus();
          }
        })
        .catch((error: unknown) => {
          if (cancelled) return;
          const message = error instanceof Error ? error.message : String(error);
          // 极端竞态下后端仍处于握手尾声（SSH_CONNECTING）：短暂退避重试，不误报断线。
          if (message.includes("SSH_CONNECTING") && attempt < 10) {
            retryTimer = setTimeout(() => attach(attempt + 1), 150);
            return;
          }
          if (!attachWarnedRef.current) {
            attachWarnedRef.current = true;
            setStreamEnded(true);
            console.warn("SSH 输出推送通道订阅失败：", error);
          }
        });
    };

    attach(0);

    return () => {
      cancelled = true;
      if (retryTimer !== undefined) clearTimeout(retryTimer);
      if (activeChannel !== null) activeChannel.onmessage = () => {};
    };
  }, [sessionId, sessionState]);

  const handleReconnectClick = useCallback(() => {
    if (!onReconnect || reconnecting) return;
    if (endpointKey && termRef.current) {
      const carryover = buildReconnectCarryover(collectBufferLines(termRef.current));
      if (carryover) stashSshScrollback(endpointKey, carryover);
    }
    onReconnect();
  }, [endpointKey, onReconnect, reconnecting]);

  // 会话建好或切回标签时补一次尺寸适配并把焦点交给 xterm：连上就能直接打字，不用先点一下终端。
  // 隐藏标签（display:none）里 focus 与排版都会被浏览器延迟，等 active 变 true 再试。
  useEffect(() => {
    if (!active) return;
    fitAndReportRef.current?.();
    if (!searchOpen) {
      termRef.current?.focus();
    }
  }, [active, searchOpen, sessionId]);

  const zoomPercent = Math.round((fontSize / DEFAULT_SSH_FONT_SIZE) * 100);

  return (
    <div className="ssh-terminal-wrap">
      {sessionState === "connecting" && (
        <div className="ssh-disconnect-banner" role="status">
          <span className="ssh-disconnect-banner-text">
            <RotateCw className="h-3 w-3 animate-spin" />
            正在建立 SSH 连接…
          </span>
        </div>
      )}
      {disconnected && (
        <div className="ssh-disconnect-banner" role="status">
          <span className="ssh-disconnect-banner-text">
            <span className="ssh-disconnect-dot" aria-hidden="true" />
            连接已断开（历史输出保留可查阅与复制）
          </span>
          {onReconnect && (
            <Button
              type="button"
              variant="primary"
              size="sm"
              className="h-6 gap-1 px-2.5 text-xs"
              disabled={reconnecting}
              onClick={handleReconnectClick}
            >
              <RotateCw className={reconnecting ? "h-3 w-3 animate-spin" : "h-3 w-3"} />
              {reconnecting ? "正在重连…" : "重新连接"}
            </Button>
          )}
        </div>
      )}
      {searchOpen && (
        <div className="ssh-terminal-search" role="search" aria-label="终端输出搜索">
          <Input
            ref={searchInputRef}
            value={searchQuery}
            onChange={(event) => {
              const next = event.target.value;
              setSearchQuery(next);
              runSearch(next, "reset");
            }}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                closeSearch();
              } else if (event.key === "Enter") {
                event.preventDefault();
                runSearch(searchQuery, event.shiftKey ? "prev" : "next");
              }
            }}
            placeholder="搜索终端输出…"
            className="h-7 w-44 text-xs"
          />
          <span className="ssh-terminal-search-count">
            {matchTotal > 0 ? `${matchCursor + 1}/${matchTotal}` : "0/0"}
          </span>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 w-7 p-0"
            title="上一处 (Shift+Enter)"
            disabled={matchTotal === 0}
            onClick={() => runSearch(searchQuery, "prev")}
          >
            <ChevronUp className="h-3.5 w-3.5" />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 w-7 p-0"
            title="下一处 (Enter)"
            disabled={matchTotal === 0}
            onClick={() => runSearch(searchQuery, "next")}
          >
            <ChevronDown className="h-3.5 w-3.5" />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 w-7 p-0"
            title="关闭搜索 (Esc)"
            onClick={closeSearch}
          >
            <X className="h-3.5 w-3.5" />
          </Button>
        </div>
      )}
      {!searchOpen && fontSize !== DEFAULT_SSH_FONT_SIZE && (
        <Button
          type="button"
          variant="soft"
          size="sm"
          className="ssh-terminal-zoom-badge h-6 px-2 text-xs"
          title="点击恢复默认字号 (Ctrl+0)"
          onClick={() => applyFontSize(0)}
        >
          {zoomPercent}%
        </Button>
      )}
      <div ref={hostRef} className="ssh-terminal-host" />
    </div>
  );
}
