// SSH 终端：xterm 负责渲染，Tauri Channel 实时推送原始字节流，输入直传 UTF-8，PTY 尺寸随容器回传。
// 页面铁律：只经 Tauri command / Channel 与后端通信，不出现 fetch / XHR / WebSocket。
import { useEffect, useRef } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Terminal, type ITheme } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { CMD } from "../../lib/commands";
import { remoteApi } from "../../lib/remoteApi";
import { canMeasureTerminalHost, TerminalSizeTracker } from "./sshTerminalSize";
import "./terminal.css";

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

/**
 * SSH 终端视图。
 * @param sessionId 后端会话 id；变化时重建终端并重新挂接推送通道
 * @param active 所在标签是否可见；切回可见时自动聚焦并补做一次尺寸适配，后台仍持续接收推送不丢缓冲
 */
export function SshTerminal({ sessionId, active = true }: { sessionId: number; active?: boolean }) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitAndReportRef = useRef<(() => void) | null>(null);
  const attachWarnedRef = useRef(false);
  const writeWarnedRef = useRef(false);

  // 终端与推送通道生命周期只跟 sessionId 走：切标签不重建、不断流，切回来即可看到最新输出与光标。
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    let disposed = false;
    attachWarnedRef.current = false;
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

    // 原始字节推送通道：后端先重放内存滚动窗口内的历史分块，再实时广播新增字节。
    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (buffer) => {
      if (disposed) return;
      try {
        const bytes = new Uint8Array(buffer);
        if (bytes.byteLength > 0) {
          term.write(bytes);
        }
      } catch (error: unknown) {
        // 绝不让异常逃出 Channel.onmessage，避免冻住 Tauri 通道序号。
        console.warn("SSH 输出块写入 xterm 失败，已跳过：", error);
      }
    };

    void invoke<void>(CMD.remoteSshAttach, {
      sessionId,
      fromCursor: 0,
      onOutput: channel,
    }).catch((error: unknown) => {
      if (disposed || attachWarnedRef.current) return;
      attachWarnedRef.current = true;
      console.warn("SSH 输出推送通道订阅失败：", error);
    });

    return () => {
      disposed = true;
      channel.onmessage = () => {};
      fitAndReportRef.current = null;
      inputSub.dispose();
      observer.disconnect();
      termRef.current = null;
      term.dispose();
    };
  }, [sessionId]);

  // 会话建好或切回标签时补一次尺寸适配并把焦点交给 xterm：连上就能直接打字，不用先点一下终端。
  // 隐藏标签（display:none）里 focus 与排版都会被浏览器延迟，等 active 变 true 再试。
  useEffect(() => {
    if (!active) return;
    fitAndReportRef.current?.();
    termRef.current?.focus();
  }, [active, sessionId]);

  return <div ref={hostRef} className="ssh-terminal-host" />;
}
