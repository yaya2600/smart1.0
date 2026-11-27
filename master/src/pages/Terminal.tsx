//! 交互终端页：向选中 agent 下发命令并展示输出流。
//!
//! 结构对齐首页 panel 语言：panel-head（标题 + agent 选择 + 操作） +
//! term-body（输出滚动区）+ term-foot（输入行 + 状态）。
//! 数据流：useTerminal() 负责下发与游标轮询，本组件只做状态与装配。
//! 常量、行着色、错误解析抽在 ./terminal/terminalText，头部与输入行各占一个文件，
//! 这样独立页与工作台内嵌的 Agent 标签共用同一套行为，不出现两处漂移。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import type { SessionRecord } from "../lib/sessionTypes";
import { useSessions } from "../lib/useSessions";
import { useTerminal } from "../lib/useTerminal";
import { useToast } from "../components/ui/toast";
import { TerminalHeader } from "./terminal/TerminalHeader";
import { TerminalFooter } from "./terminal/TerminalFooter";
import {
  HISTORY_LIMIT,
  TerminalErrorPop,
  describeTerminalError,
  entryClass,
  renderEntry,
} from "./terminal/terminalText";

/** 终端页入参。 */
export interface TerminalProps {
  /** 是否内嵌在工作台：隐藏「返回会话」，其余行为不变 */
  embedded?: boolean;
  /** 固定目标：内嵌工作台时由一级标签决定，不再自动挑人或跟随会话列表 */
  fixedAgentId?: string;
  /** 从会话抽屉带入的目标 agent id；为空时自动选第一个会话 */
  initialAgentId?: string;
  /** 工作台内是否当前可见：隐藏时停止轮询，避免后台空转 */
  active?: boolean;
}

/** 交互终端页组件。 */
export function Terminal({ embedded = false, fixedAgentId, initialAgentId, active = true }: TerminalProps) {
  const navigate = useNavigate();
  const toast = useToast();
  const { sessions, error: sessionsError } = useSessions();
  // 目标 agent：固定目标优先，其次外部带入值；用户手动改过之后以本地选择为准
  const [agentId, setAgentId] = useState<string>(fixedAgentId ?? initialAgentId ?? "");
  const [agentTouched, setAgentTouched] = useState(false);
  const [input, setInput] = useState("");
  const [history, setHistory] = useState<string[]>([]);
  const [historyCursor, setHistoryCursor] = useState<number | null>(null);
  // 只有选中真实 agent 后才允许下发；会话列表为空时按钮保持禁用。
  const canTask = Boolean(agentId);

  // 不可见时关掉自动轮询：输出游标保留，切回来继续拉，不重放旧缓冲。
  const { entries, error, pending, clear, run } = useTerminal(agentId, active);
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
  // 固定目标时只保留它自己，避免下拉把用户带到别的会话。
  const options = useMemo(() => {
    if (fixedAgentId) {
      const row = sessions.find((item: SessionRecord) => item.id === fixedAgentId);
      return [{ id: fixedAgentId, label: row?.host ?? fixedAgentId }];
    }
    return sessions.map((row: SessionRecord) => ({ id: row.id, label: row.host }));
  }, [fixedAgentId, sessions]);

  useEffect(() => {
    // 固定目标由工作台一级标签决定，页面不得再改选
    if (fixedAgentId) return;
    // 用户手动选过就不再自动改，避免覆盖选择
    if (agentTouched) return;
    if (initialAgentId) {
      if (agentId !== initialAgentId) setAgentId(initialAgentId);
      return;
    }
    // 必须等真实会话列表到位再自动选人。
    if (options.length === 0) return;
    // 当前选择不在真实列表里时，落到第一个真实会话。
    if (agentId && options.some((option) => option.id === agentId)) return;
    setAgentId(options[0].id);
  }, [agentId, agentTouched, fixedAgentId, initialAgentId, options]);

  // 新输出到达时保持贴底（仅当用户本来就停在底部，不打断向上翻看）。
  useEffect(() => {
    const node = scrollRef.current;
    if (!node) return;
    const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 40;
    if (atBottom) {
      node.scrollTop = node.scrollHeight;
    }
  }, [entries]);

  // Ctrl+L 清屏（常见终端习惯）；隐藏标签不响应，避免清掉后台会话的缓冲。
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "l") {
        event.preventDefault();
        clear();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [clear, active]);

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

  const selectAgent = useCallback((id: string) => {
    setAgentTouched(true);
    setAgentId(id);
  }, []);

  return (
    <section className={embedded ? "panel term-panel is-embedded" : "panel term-panel"} aria-label="交互终端">
      <TerminalHeader
        agentId={agentId}
        options={options}
        sessionsError={sessionsError}
        canTask={canTask}
        pending={pending}
        embedded={embedded}
        fixed={Boolean(fixedAgentId)}
        onSelectAgent={selectAgent}
        onBack={() => navigate("/")}
        onQuickCommand={(command) => void run(command)}
        onCopy={() => void onCopy()}
        onClear={clear}
      />

      <div className="term-stage">
        <div className="term-body" ref={scrollRef}>
          {entries.length === 0 ? (
            <div className="empty">
              <h3>暂无输出</h3>
              <p>
                {fixedAgentId
                  ? "在下方输入命令，或点击上方快捷按钮"
                  : "选择会话并输入命令，或点击上方快捷按钮"}
              </p>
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
          <TerminalErrorPop view={errorView} onDismiss={() => setErrorDismissed(true)} />
        ) : null}
      </div>

      <TerminalFooter
        input={input}
        inputRef={inputRef}
        hasTarget={canTask}
        pending={pending}
        onChange={setInput}
        onKeyDown={onInputKeyDown}
        onSubmit={() => void submit()}
      />
    </section>
  );
}
