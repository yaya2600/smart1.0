//! 交互终端页：向选中 agent 下发命令并展示输出流。
//!
//! 结构对齐首页 panel 语言：panel-head（标题 + agent 选择 + 操作） +
//! term-body（输出滚动区）+ term-foot（输入行 + 状态）。
//! 数据流：useTerminal() 负责下发与游标轮询，本组件只做渲染与交互。
//! agent 列表来自 useSessions()，与首页同源，避免两处各拉一次。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import type { SessionRecord } from "../data/mockSessions";
import { useSessions } from "../lib/useSessions";
import { useTerminal } from "../lib/useTerminal";
import type { AgentOutputEntry } from "../lib/agentTypes";
import { IconClose, IconTerminal, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";

/** 输入历史最大条数：按上下键回看最近命令。 */
const HISTORY_LIMIT = 50;

/**
 * 常用命令快捷按钮：减少手敲。
 *
 * 注意 command 里**不要**带 `shell ` 前缀：团队服务器会把 CommandLine
 * 原样交给 cmd.exe 执行（经 `/c` 包装），带上前缀会让命令行变成
 * `cmd /c "shell whoami"`，直接报「不是内部或外部命令」。
 * 与 client-cli 的 `agent exec --cmd whoami` 行为保持一致。
 */
const QUICK_COMMANDS: { label: string; command: string }[] = [
  { label: "whoami", command: "whoami" },
  { label: "ipconfig", command: "ipconfig /all" },
  { label: "ps", command: "tasklist /v" },
  { label: "pwd", command: "cd" },
];

/** 终端错误的结构化展示：把 HTTP 状态码与业务错误码从原始文本里拆出来。 */
interface TerminalErrorView {
  /** HTTP 状态码文案，如 `HTTP 404`；非 HTTP 错误时为 null。 */
  status: string | null;
  /** teamserver 返回的业务错误码，如 `agent_not_found`；无法解析时为 null。 */
  code: string | null;
  /** 给用户看的主错误文案。 */
  message: string;
}

/**
 * 解析终端请求错误，避免把整段 URL + JSON 原样塞进提示卡。
 *
 * teamserver 的典型错误形如：
 * `https://.../output returned HTTP 404. {"error":{"code":"agent_not_found","message":"..."}}`
 * 解析失败时原样返回，保证任何错误都不会被吞掉。
 */
function describeTerminalError(raw: string): TerminalErrorView {
  // teamserver 目前用冒号（`HTTP 404:`），历史上也有句点写法，两种都兼容。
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

/** 输出类型到 CSS 类名的映射：determines line coloring。 */
function entryClass(entry: AgentOutputEntry): string {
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
 * 否则原样输出 agent 返回内容；带退出码时追加状态标记。
 */
function renderEntry(entry: AgentOutputEntry): string {
  const body = entry.output.trimEnd();
  if (!body) {
    return entry.command_line ? `› ${entry.command_line}` : "";
  }
  if (entry.exit_code !== null && entry.exit_code !== 0) {
    return `[exit ${entry.exit_code}] ${body}`;
  }
  return body;
}

/**
 * 交互终端页组件。
 *
 * @param initialAgentId 从会话抽屉带入的目标 agent id；为空时自动选第一个会话
 */
export function Terminal({ initialAgentId }: { initialAgentId?: string }) {
  const navigate = useNavigate();
  const toast = useToast();
  const { sessions, usingFallback } = useSessions();
  // 目标 agent：优先用外部带入值；用户手动改过之后以本地选择为准
  const [agentId, setAgentId] = useState<string>(initialAgentId ?? "");
  // 演示数据态禁止下发：演示 id（如 a41f2c）不是合法 teamserver agent 编号，
  // 打过去会落到一个不相干的真实 agent 上。
  const canTask = Boolean(agentId) && !usingFallback;
  const [agentTouched, setAgentTouched] = useState(false);
  const [input, setInput] = useState("");
  const [history, setHistory] = useState<string[]>([]);
  const [historyCursor, setHistoryCursor] = useState<number | null>(null);

  const { entries, error, pending, clear, run } = useTerminal(agentId);
  const scrollRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  // 错误浮层是否被手动关闭；error 每次变化都重新展开，避免新错误被旧状态吞掉。
  const [errorDismissed, setErrorDismissed] = useState(false);
  // 错误卡片只展示解析后的关键信息，原始 URL 与 JSON 不再直接铺在界面上。
  const errorView = useMemo(() => (error ? describeTerminalError(error) : null), [error]);

  useEffect(() => {
    setErrorDismissed(false);
  }, [error]);

  // agent 候选项：直接从会话列表取 id + 主机名，未选时默认第一个。
  const options = useMemo(
    () => sessions.map((row: SessionRecord) => ({ id: row.id, label: row.host })),
    [sessions],
  );

  useEffect(() => {
    // 用户手动选过就不再自动改，避免覆盖选择
    if (agentTouched) return;
    if (initialAgentId) {
      if (agentId !== initialAgentId) setAgentId(initialAgentId);
      return;
    }
    // 演示数据里的 id（如 a41f2c）不是合法 teamserver 编号，选中后会立刻打出 404，
    // 因此必须等真实会话列表到位再自动选人。
    if (usingFallback || options.length === 0) return;
    // 当前选择不在真实列表里（还没选，或仍停留在演示 id）时，落到第一个真实会话。
    if (agentId && options.some((option) => option.id === agentId)) return;
    setAgentId(options[0].id);
  }, [agentId, agentTouched, initialAgentId, options, usingFallback]);

  // 新输出到达时保持贴底（仅当用户本来就停在底部，不打断向上翻看）。
  useEffect(() => {
    const node = scrollRef.current;
    if (!node) return;
    const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 40;
    if (atBottom) {
      node.scrollTop = node.scrollHeight;
    }
  }, [entries]);

  // Ctrl+L 清屏（常见终端习惯）
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "l") {
        event.preventDefault();
        clear();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [clear]);

  const submit = useCallback(async () => {
    const line = input.trim();
    if (!line) return;
    setInput("");
    setHistory((prev) => [line, ...prev].slice(0, HISTORY_LIMIT));
    setHistoryCursor(null);
    await run(line);
  }, [input, run]);

  // 回车下发；上/下键翻历史。
  const onInputKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLInputElement>) => {
      if (event.key === "Enter") {
        event.preventDefault();
        void submit();
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        if (history.length === 0) return;
        const next = historyCursor === null ? 0 : Math.min(historyCursor + 1, history.length - 1);
        setHistoryCursor(next);
        setInput(history[next]);
        return;
      }
      if (event.key === "ArrowDown") {
        event.preventDefault();
        if (historyCursor === null) return;
        const next = historyCursor - 1;
        setHistoryCursor(next);
        setInput(next < 0 ? "" : history[next]);
      }
    },
    [history, historyCursor, submit],
  );

  const onCopy = useCallback(async () => {
    const text = entries.map(renderEntry).filter(Boolean).join("\n");
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      toast("输出已复制", "success");
    } catch {
      toast("复制失败：浏览器拒绝访问剪贴板", "error");
    }
  }, [entries, toast]);

  return (
    <section className="panel term-panel" aria-label="交互终端">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconTerminal className="i-14" /> 交互终端
          </span>
          <label className="term-agent-picker">
            <span className="term-agent-label">目标</span>
            <select
              className="term-select"
              value={agentId}
              onChange={(event) => {
                setAgentTouched(true);
                setAgentId(event.target.value);
              }}
              disabled={options.length === 0}
            >
              {options.length === 0 ? <option value="">无可用会话</option> : null}
              {options.map((option) => (
                <option key={option.id} value={option.id}>
                  {option.label} ({option.id})
                </option>
              ))}
            </select>
          </label>
          {usingFallback ? <span className="term-badge is-warn">演示数据</span> : null}
        </div>
        <div className="panel-actions">
          <button type="button" className="btn btn-ghost" onClick={() => navigate("/")}>
            ← 返回会话
          </button>
          {QUICK_COMMANDS.map((item) => (
            <button
              key={item.label}
              type="button"
              className="btn btn-ghost"
              disabled={!canTask || pending}
              onClick={() => void run(item.command)}
            >
              {item.label}
            </button>
          ))}
          <button type="button" className="btn btn-ghost" onClick={() => void onCopy()}>
            复制
          </button>
          <button type="button" className="btn btn-ghost" onClick={clear}>
            清屏
          </button>
        </div>
      </div>

      <div className="term-stage">
        <div className="term-body" ref={scrollRef}>
          {entries.length === 0 ? (
            <div className="empty">
              <h3>暂无输出</h3>
              <p>选择会话并输入命令，或点击上方快捷按钮</p>
            </div>
          ) : (
            entries.map((entry) => {
              const text = renderEntry(entry);
              if (!text) return null;
              return (
                <div className={entryClass(entry)} key={entry.id}>
                  <span className="term-time mono">{entry.received_at}</span>
                  <span className="term-text">{text}</span>
                </div>
              );
            })
          )}
        </div>

        {errorView && !errorDismissed ? (
          <div className="term-error-pop" role="alert" aria-live="assertive">
            <span className="term-error-icon">
              <IconWarning className="i-16" />
            </span>
            <div className="term-error-copy">
              <strong>终端请求失败</strong>
              {errorView.status || errorView.code ? (
                <div className="term-error-meta">
                  {errorView.status ? (
                    <span className="term-error-status">{errorView.status}</span>
                  ) : null}
                  {errorView.code ? (
                    <span className="term-error-code">{errorView.code}</span>
                  ) : null}
                </div>
              ) : null}
              <p>{errorView.message}</p>
            </div>
            <button
              type="button"
              className="term-error-close"
              aria-label="关闭错误提示"
              onClick={() => setErrorDismissed(true)}
            >
              <IconClose className="i-12" />
            </button>
          </div>
        ) : null}
      </div>

      <div className="term-foot">
        <span className="term-prompt mono">›</span>
        <input
          ref={inputRef}
          className="term-input"
          value={input}
          placeholder={
            !agentId
              ? "请先选择会话"
              : usingFallback
                ? "演示数据模式：请连接 teamserver 后下发命令"
                : "输入命令后回车，例如 shell whoami"
          }
          disabled={!canTask}
          onChange={(event) => setInput(event.target.value)}
          onKeyDown={onInputKeyDown}
          spellCheck={false}
          autoComplete="off"
        />
        <button
          type="button"
          className="btn btn-primary"
          disabled={!agentId || pending || !input.trim()}
          onClick={() => void submit()}
        >
          {pending ? "执行中…" : "执行"}
        </button>
      </div>
    </section>
  );
}
