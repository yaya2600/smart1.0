// SSH 终端：xterm 负责渲染，50ms 游标轮询负责增量输出，PTY 尺寸随容器回传。
// 页面铁律：只经 remoteApi 的 Tauri command 与后端通信，不出现 fetch / XHR / WebSocket。
import { useEffect, useRef } from "react";
import { Terminal, type ITheme } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { remoteApi } from "../../lib/remoteApi";
import "./terminal.css";

/** 轮询间隔（毫秒）：50ms 兼顾回显延迟与 IPC 压力；后端按游标返回增量，空结果很便宜。 */
const POLL_INTERVAL_MS = 50;
/** 单次 btoa 的字节上限：String.fromCharCode 展开参数过多会爆栈，超过就分块拼接。 */
const BASE64_CHUNK_BYTES = 8192;
/** 终端字号（像素）：fit 插件按它算字符格，rows/cols 与之一一对应，改字号必须同步回传尺寸。 */
const FONT_SIZE_PX = 13;
/** 回滚缓冲行数：够看清最近输出，又不至于让内存随长会话无限增长。 */
const SCROLLBACK_LINES = 5000;
/** 取不到 --mono 时的兜底字体：只是为了 xterm 的 canvas 字体解析不失败，不引入新色板。 */
const FALLBACK_FONT_FAMILY = "monospace";

/**
 * 从容器上读设计 token 组装 xterm 主题。
 * 缺失的变量留 undefined，交给 xterm 默认值；不在组件里另抄一套色值。
 */
function readTheme(style: CSSStyleDeclaration): ITheme {
  const token = (name: string) => style.getPropertyValue(name).trim() || undefined;
  return {
    background: token("--surface"),
    foreground: token("--text"),
    cursor: token("--accent"),
    cursorAccent: token("--surface"),
    selectionBackground: token("--accent-soft"),
  };
}

/** UTF-8 文本转标准 base64；分块避免大段粘贴时 fromCharCode 参数过多爆栈。 */
function base64FromUtf8(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let start = 0; start < bytes.length; start += BASE64_CHUNK_BYTES) {
    const chunk = bytes.subarray(start, start + BASE64_CHUNK_BYTES);
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

/** base64 转字节：交给 xterm 按 UTF-8 解码，中文与宽字符都不会被按 Latin-1 撕开。 */
function base64ToBytes(data: string): Uint8Array {
  const binary = atob(data);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/**
 * SSH 终端视图。
 * @param sessionId 后端会话 id；变化时重建终端并从游标 0 重新拉取
 * @param active 所在标签是否可见；false 只停轮询，不销毁终端，切回来能接上原上下文
 */
export function SshTerminal({ sessionId, active = true }: { sessionId: number; active?: boolean }) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const cursorRef = useRef(0);
  const readWarnedRef = useRef(false);
  const writeWarnedRef = useRef(false);

  // 终端生命周期只跟 sessionId 走：切标签不重建，避免丢失滚动缓冲与光标位置。
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    cursorRef.current = 0;
    readWarnedRef.current = false;
    writeWarnedRef.current = false;

    const style = getComputedStyle(host);
    const fontFamily = style.getPropertyValue("--mono").trim() || FALLBACK_FONT_FAMILY;
    const term = new Terminal({
      fontSize: FONT_SIZE_PX,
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

    // 只在行列真的变了才打 RPC，ResizeObserver 抖动时不至于把命令队列塞满。
    let sentRows = -1;
    let sentCols = -1;
    const reportSize = () => {
      // 容器还没布局（如隐藏标签首次挂载）时可能是 0 行，等下一次观察再报。
      if (term.rows <= 0 || term.cols <= 0) return;
      if (term.rows === sentRows && term.cols === sentCols) return;
      sentRows = term.rows;
      sentCols = term.cols;
      void remoteApi.sshResize(sessionId, term.rows, term.cols).catch(() => {
        // 会话可能已关闭；尺寸丢失不影响后续输入输出，下次变化会再报。
      });
    };

    const fitAndReport = () => {
      try {
        fit.fit();
      } catch {
        // 容器尺寸为 0 时 fit 会抛错；吞掉等下一次观察，不能因此拆掉终端。
      }
      reportSize();
    };

    fitAndReport();

    const observer = new ResizeObserver(fitAndReport);
    observer.observe(host);

    const inputSub = term.onData((data) => {
      void remoteApi.sshWrite(sessionId, base64FromUtf8(data)).catch((error: unknown) => {
        if (!writeWarnedRef.current) {
          writeWarnedRef.current = true;
          console.warn("SSH 写入失败，本节会话后续失败将静默：", error);
        }
      });
    });

    return () => {
      inputSub.dispose();
      observer.disconnect();
      termRef.current = null;
      term.dispose();
    };
  }, [sessionId]);

  // 会话建好或切回标签时把焦点交给 xterm：连上就能直接打字，不用先点一下终端。
  // 隐藏标签（display:none）里 focus 会被浏览器忽略，等 active 变 true 再试。
  useEffect(() => {
    if (!active) return;
    termRef.current?.focus();
  }, [active, sessionId]);

  // 轮询单独成 effect：active 切换只起停计时器，终端与游标都保留，切回来还能续读。
  useEffect(() => {
    if (!active) return;

    let stopped = false;
    let inFlight = false;

    const tick = async () => {
      const term = termRef.current;
      // 同一时刻只放一个 sshRead 在飞，避免 50ms 定时器在慢 IPC 上堆叠。
      if (!term || inFlight || stopped) return;
      inFlight = true;
      try {
        const chunk = await remoteApi.sshRead(sessionId, cursorRef.current);
        if (stopped) return;
        cursorRef.current = chunk.cursor;
        if (chunk.data) {
          term.write(base64ToBytes(chunk.data));
        }
        // 成功一次就重新武装告警，长会话里偶发故障各报一次，而不是一直哑掉。
        readWarnedRef.current = false;
      } catch (error: unknown) {
        if (!readWarnedRef.current) {
          readWarnedRef.current = true;
          console.warn("SSH 增量读取失败，继续轮询：", error);
        }
      } finally {
        inFlight = false;
      }
    };

    const timer = window.setInterval(() => {
      void tick();
    }, POLL_INTERVAL_MS);
    void tick();

    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [sessionId, active]);

  return <div ref={hostRef} className="ssh-terminal-host" />;
}
