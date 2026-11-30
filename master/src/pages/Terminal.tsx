//! 交互终端视图（工作台 Agent 二级页签）：向当前 agent 下发命令并展示输出流。
//!
//! 结构对齐首页 panel 语言：panel-head（标题 + 快捷命令 + 操作）+
//! term-body（输出滚动区）+ term-foot（输入行 + 状态）。
//! 数据流：useTerminal() 负责下发与游标轮询，本组件只做状态与装配。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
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

/** 终端视图入参。 */
export interface TerminalProps {
  /** 目标 agent id（由工作台一级标签固定） */
  agentId: string;
  /** 工作台内是否当前可见：隐藏时停止轮询，避免后台空转 */
  active?: boolean;
}

/** 交互终端视图组件。 */
export function Terminal({ agentId, active = true }: TerminalProps) {
  const toast = useToast();
  const { error: sessionsError } = useSessions();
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

  return (
    <section className="panel term-panel is-embedded" aria-label="交互终端">
      <TerminalHeader
        sessionsError={sessionsError}
        canTask={canTask}
        pending={pending}
        onQuickCommand={(command) => void run(command)}
        onCopy={() => void onCopy()}
        onClear={clear}
      />

      <div className="term-stage">
        <div className="term-body" ref={scrollRef}>
          {entries.length === 0 ? (
            <div className="empty">
              <h3>暂无输出</h3>
              <p>在下方输入命令，或点击上方快捷按钮</p>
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
