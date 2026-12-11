// 终端页的常量与纯文本渲染：主组件只做装配，行着色与错误解析都在这里。
// 独立成文件是为了让终端页压到 300 行以内，同时不把「为什么这么显示」的规则散进布局代码。
import { IconClose, IconWarning } from "../../components/icons";
import type { AgentOutputEntry } from "../../lib/agentTypes";

/** 输入历史最大条数：按上下键回看最近命令。 */
export const HISTORY_LIMIT = 50;

/**
 * 常用命令快捷按钮：减少手敲。
 *
 * 注意 command 里**不要**带 `shell ` 前缀：团队服务器会把 CommandLine
 * 原样交给 cmd.exe 执行（经 `/c` 包装），带上前缀会让命令行变成
 * `cmd /c "shell whoami"`，直接报「不是内部或外部命令」。
 */
/** Windows 常用快捷命令（Specter / Archon）。 */
export const WINDOWS_QUICK_COMMANDS: { label: string; command: string }[] = [
  { label: "whoami", command: "whoami" },
  { label: "ipconfig", command: "ipconfig /all" },
  { label: "ps", command: "tasklist /v" },
  { label: "pwd", command: "cd" },
];

/** Linux 常用快捷命令（Phantom）。 */
export const LINUX_QUICK_COMMANDS: { label: string; command: string }[] = [
  { label: "id", command: "id" },
  { label: "ip", command: "ip addr" },
  { label: "ps", command: "ps aux" },
  { label: "pwd", command: "pwd" },
];

/** 保留旧导出名（默认 Windows 快捷命令列表）。 */
export const QUICK_COMMANDS = WINDOWS_QUICK_COMMANDS;

/** 终端错误的结构化展示：把 HTTP 状态码与业务错误码从原始文本里拆出来。 */
export interface TerminalErrorView {
  /** HTTP 状态码文案，如 `HTTP 404`；非 HTTP 错误时为 null。 */
  status: string | null;
  /** 本机 Core 返回的业务错误码，如 `agent_not_found`；无法解析时为 null。 */
  code: string | null;
  /** 给用户看的主错误文案。 */
  message: string;
}

/**
 * 解析终端请求错误，避免把整段 URL + JSON 原样塞进提示卡。
 *
 * 本机 Core 的典型错误形如：
 * `https://.../output returned HTTP 404. {"error":{"code":"agent_not_found","message":"..."}}`
 * 解析失败时原样返回，保证任何错误都不会被吞掉。
 */
export function describeTerminalError(raw: string): TerminalErrorView {
  // 本机 Core 目前用冒号（`HTTP 404:`），历史上也有句点写法，两种都兼容。
  const httpMatch = raw.match(/returned HTTP (\d{3})[:.]\s*([\s\S]*)$/);
  if (!httpMatch) {
    return { status: null, code: null, message: raw };
  }
  const status = `HTTP ${httpMatch[1]}`;
  const tail = httpMatch[2].trim();
  try {
    const parsed = JSON.parse(tail) as {
      error?: { code?: unknown; message?: unknown };
    };
    const code = typeof parsed.error?.code === "string" ? parsed.error.code : null;
    const message = typeof parsed.error?.message === "string" ? parsed.error.message : tail;
    return { status, code, message: message || raw };
  } catch {
    return { status, code: null, message: tail || raw };
  }
}

/** 输出类型到 CSS 类名的映射：决定每行颜色。 */
export function entryClass(entry: AgentOutputEntry): string {
  const type = entry.response_type.toUpperCase();
  if (type.includes("ERROR")) return "term-line is-error";
  if (type.includes("EXIT")) return "term-line is-exit";
  // 命令回显单独着色：让「谁发起了这条命令」一眼可辨。
  if (entry.command_line && !entry.output.trim()) return "term-line is-command";
  return "term-line";
}

/**
 * 把一条输出条目渲染为一行文本。
 *
 * 规范：命令回显（有 command_line 且 output 为空）以 `›` 前缀标出，
 * 否则原样输出 agent 返回内容；带非零退出码时追加状态标记。
 */
export function renderEntry(entry: AgentOutputEntry): string {
  const body = entry.output.trimEnd();
  if (!body) {
    return entry.command_line ? `› ${entry.command_line}` : "";
  }
  if (entry.exit_code !== null && entry.exit_code !== 0) {
    return `[exit ${entry.exit_code}] ${body}`;
  }
  return body;
}

/** 错误浮层：只展示解析后的关键信息，原始 URL 与 JSON 不铺到界面上。 */
export function TerminalErrorPop({ view, onDismiss }: { view: TerminalErrorView; onDismiss: () => void }) {
  return (
    <div className="term-error-pop" role="alert" aria-live="assertive">
      <span className="term-error-icon">
        <IconWarning className="i-16" />
      </span>
      <div className="term-error-copy">
        <strong>终端请求失败</strong>
        {view.status || view.code ? (
          <div className="term-error-meta">
            {view.status ? <span className="term-error-status">{view.status}</span> : null}
            {view.code ? <span className="term-error-code">{view.code}</span> : null}
          </div>
        ) : null}
        <p>{view.message}</p>
      </div>
      <button type="button" className="term-error-close" aria-label="关闭错误提示" onClick={onDismiss}>
        <IconClose className="i-12" />
      </button>
    </div>
  );
}
