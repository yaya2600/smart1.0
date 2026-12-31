//! 交互终端视图（工作台 Agent 二级页签）：向当前 agent 下发命令并展示输出流。
//!
//! WP-4.1：按 Agent 家族提供命令自动补全弹层、Ctrl+R 历史模糊搜索与本地持久化历史、
//! 单条长输出一键折叠、单条复制与「发给 AI 分析」。
//! 数据流：useTerminal() 负责事件驱动增量拉取，本组件只做状态与装配。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Copy, Sparkles } from "lucide-react";
import { Button } from "../components/ui/button";
import { EmptyState } from "../components/ui/empty-state";
import { useSessions } from "../lib/useSessions";
import { useTerminal } from "../lib/useTerminal";
import { useToast } from "../components/ui/toast";
import { writeClipboardText } from "../lib/clipboard";
import {
  buildTerminalAiContextDetail,
  collapseOutputPreview,
  detectAgentPlatform,
  fuzzySearchHistory,
  pushTerminalHistory,
  shouldCollapseOutput,
  suggestAgentCommands,
} from "../lib/agentTerminalAssist";
import { TerminalHeader, type ShellOption } from "./terminal/TerminalHeader";
import { TerminalFooter } from "./terminal/TerminalFooter";
import {
  HISTORY_LIMIT,
  LINUX_QUICK_COMMANDS,
  TerminalErrorPop,
  WINDOWS_QUICK_COMMANDS,
  describeTerminalError,
  entryClass,
  renderEntry,
} from "./terminal/terminalText";

/** 终端视图入参。 */
export interface TerminalProps {
  /** 目标 agent id（由工作台一级标签固定） */
  agentId: string;
  /** 工作台内是否当前可见：隐藏时停止对账与全局快捷键，避免后台空转 */
  active?: boolean;
}

/** 读取某个 Agent 的本地历史命令（损坏数据静默回落空数组）。 */
function loadAgentHistory(agentId: string): string[] {
  if (!agentId) return [];
  try {
    const raw = localStorage.getItem(`smartlink:agent-term-history:${agentId}`);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((item): item is string => typeof item === "string").slice(0, HISTORY_LIMIT);
  } catch {
    return [];
  }
}

/** 持久化某个 Agent 的本地历史命令。 */
function saveAgentHistory(agentId: string, history: readonly string[]): void {
  if (!agentId) return;
  try {
    localStorage.setItem(`smartlink:agent-term-history:${agentId}`, JSON.stringify(history));
  } catch {
    // localStorage 受限时静默降级为仅内存历史。
  }
}

/** Windows 原生 Shell 列表（直调，不再用 cmd.exe 嵌套 PowerShell）。 */
const WINDOWS_SHELL_OPTIONS: readonly ShellOption[] = [
  { label: "CMD", program: "C:\\Windows\\System32\\cmd.exe" },
  { label: "PowerShell", program: "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" },
];

/** Linux 原生 Shell 列表（Phantom 支持 /bin/sh 与 /bin/bash 直调）。 */
const LINUX_SHELL_OPTIONS: readonly ShellOption[] = [
  { label: "sh", program: "/bin/sh" },
  { label: "bash", program: "/bin/bash" },
];

/** 交互终端视图组件。 */
export function Terminal({ agentId, active = true }: TerminalProps) {
  const toast = useToast();
  const { sessions, error: sessionsError } = useSessions();
  const [input, setInput] = useState("");
  const [history, setHistory] = useState<string[]>(() => loadAgentHistory(agentId));
  const [historyCursor, setHistoryCursor] = useState<number | null>(null);
  const [suggestionsDismissed, setSuggestionsDismissed] = useState(false);
  const [suggestionIndex, setSuggestionIndex] = useState(0);
  const [historySearchOpen, setHistorySearchOpen] = useState(false);
  const [historyQuery, setHistoryQuery] = useState("");
  // 单条长输出展开集合（默认折叠超过阈值行数的输出，避免刷屏）。
  const [expandedEntryIds, setExpandedEntryIds] = useState<Set<number>>(() => new Set());

  const canTask = Boolean(agentId);
  const currentSession = useMemo(
    () => sessions.find((row) => row.id === agentId) ?? null,
    [agentId, sessions],
  );
  const platform = useMemo(
    () => detectAgentPlatform(currentSession?.agent, currentSession?.os),
    [currentSession?.agent, currentSession?.os],
  );
  const shellOptions = useMemo(
    () => (platform === "linux" ? LINUX_SHELL_OPTIONS : WINDOWS_SHELL_OPTIONS),
    [platform],
  );
  const quickCommands = useMemo(
    () => (platform === "linux" ? LINUX_QUICK_COMMANDS : WINDOWS_QUICK_COMMANDS),
    [platform],
  );
  const [selectedShell, setSelectedShell] = useState<string>(() => shellOptions[0].program);

  useEffect(() => {
    if (!shellOptions.some((item) => item.program === selectedShell)) {
      setSelectedShell(shellOptions[0].program);
    }
  }, [shellOptions, selectedShell]);

  useEffect(() => {
    setHistory(loadAgentHistory(agentId));
    setHistoryCursor(null);
    setExpandedEntryIds(new Set());
  }, [agentId]);

  const { entries, error, pending, clear, run } = useTerminal(agentId, active);
  const scrollRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  const [errorDismissed, setErrorDismissed] = useState(false);
  const errorView = useMemo(() => (error ? describeTerminalError(error) : null), [error]);

  useEffect(() => {
    setErrorDismissed(false);
  }, [error]);

  const suggestions = useMemo(
    () => (suggestionsDismissed ? [] : suggestAgentCommands(input, platform, history)),
    [history, input, platform, suggestionsDismissed],
  );

  useEffect(() => {
    setSuggestionIndex(0);
  }, [suggestions.length, input]);

  const historyMatches = useMemo(
    () => fuzzySearchHistory(history, historyQuery),
    [history, historyQuery],
  );

  // 新输出到达时保持贴底（仅当用户本来就停在底部，不打断向上翻看）。
  useEffect(() => {
    const node = scrollRef.current;
    if (!node) return;
    const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 40;
    if (atBottom) {
      node.scrollTop = node.scrollHeight;
    }
  }, [entries]);

  // Ctrl+L 清屏，Ctrl+R 打开历史模糊搜索；隐藏标签不响应。
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.shiftKey || event.altKey) return;
      const key = event.key.toLowerCase();
      if (key === "l") {
        event.preventDefault();
        clear();
      } else if (key === "r") {
        event.preventDefault();
        setHistorySearchOpen(true);
        setHistoryQuery("");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [clear, active]);

  const submit = useCallback(async () => {
    const line = input.trim();
    if (!line) return;
    setInput("");
    setSuggestionsDismissed(false);
    setHistory((prev) => {
      const next = pushTerminalHistory(prev, line, HISTORY_LIMIT);
      saveAgentHistory(agentId, next);
      return next;
    });
    setHistoryCursor(null);
    // 自动补全词典提供的 `screenshot` 走原生 CommandScreenshot(2510)，不要交给 shell 执行。
    if (line.toLowerCase() === "screenshot") {
      await run(line, "screenshot");
      return;
    }
    await run(line, "shell", { program: selectedShell });
  }, [agentId, input, run, selectedShell]);

  const pickSuggestion = useCallback((command: string) => {
    setInput(command);
    setSuggestionsDismissed(true);
    setHistoryCursor(null);
    inputRef.current?.focus();
  }, []);

  const pickHistory = useCallback((command: string) => {
    setInput(command);
    setSuggestionsDismissed(true);
    setHistorySearchOpen(false);
    setHistoryCursor(null);
    inputRef.current?.focus();
  }, []);

  const onInputChange = useCallback((value: string) => {
    setInput(value);
    setSuggestionsDismissed(false);
    setHistoryCursor(null);
  }, []);

  // Tab / 回车 / 上下键：补全弹层打开时优先驱动补全，否则翻历史或提交。
  const onInputKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLInputElement>) => {
      if (event.key === "Escape" && suggestions.length > 0) {
        event.preventDefault();
        setSuggestionsDismissed(true);
        return;
      }
      if (event.key === "Tab" && suggestions.length > 0) {
        event.preventDefault();
        const chosen = suggestions[suggestionIndex] ?? suggestions[0];
        if (chosen) pickSuggestion(chosen.command);
        return;
      }
      if (event.key === "Enter") {
        event.preventDefault();
        void submit();
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        if (suggestions.length > 0) {
          setSuggestionIndex((prev) => (prev - 1 + suggestions.length) % suggestions.length);
          return;
        }
        if (history.length === 0) return;
        const next = historyCursor === null ? 0 : Math.min(historyCursor + 1, history.length - 1);
        setHistoryCursor(next);
        setSuggestionsDismissed(true);
        setInput(history[next]);
        return;
      }
      if (event.key === "ArrowDown") {
        event.preventDefault();
        if (suggestions.length > 0) {
          setSuggestionIndex((prev) => (prev + 1) % suggestions.length);
          return;
        }
        if (historyCursor === null) return;
        const next = historyCursor - 1;
        setHistoryCursor(next);
        setSuggestionsDismissed(true);
        setInput(next < 0 ? "" : history[next]);
      }
    },
    [history, historyCursor, pickSuggestion, submit, suggestionIndex, suggestions],
  );

  const copyText = useCallback(
    async (text: string, successLabel: string) => {
      if (!text) return;
      const ok = await writeClipboardText(text);
      toast(ok ? successLabel : "复制失败：剪贴板不可用或权限被拒绝", ok ? "info" : "error");
    },
    [toast],
  );

  const onCopyAll = useCallback(() => {
    const text = entries.map(renderEntry).filter(Boolean).join("\n");
    void copyText(text, "全部输出已复制");
  }, [copyText, entries]);

  const sendToAi = useCallback(
    (text: string, commandLine?: string | null) => {
      const detail = buildTerminalAiContextDetail(agentId, text, commandLine);
      window.dispatchEvent(new CustomEvent("smartlink:ai-context", { detail }));
      toast("已将终端输出附加到右侧 AI 上下文", "info");
    },
    [agentId, toast],
  );

  const toggleExpand = useCallback((id: number) => {
    setExpandedEntryIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  return (
    <section className="panel term-panel is-embedded" aria-label="交互终端">
      <TerminalHeader
        sessionsError={sessionsError}
        canTask={canTask}
        pending={pending}
        shellOptions={shellOptions}
        selectedShell={selectedShell}
        onSelectShell={setSelectedShell}
        quickCommands={quickCommands}
        onQuickCommand={(command) => void run(command, "shell", { program: selectedShell })}
        onCopy={onCopyAll}
        onClear={clear}
      />

      <div className="term-stage">
        <div className="term-body" ref={scrollRef}>
          {entries.length === 0 ? (
            <EmptyState
              title="暂无输出"
              description="在下方输入命令（支持 Tab 补全与 Ctrl+R 搜索历史），或点击上方快捷按钮"
            />
          ) : (
            entries.map((entry) => {
              const text = renderEntry(entry);
              if (!text) return null;
              const collapsible = shouldCollapseOutput(text);
              const expanded = expandedEntryIds.has(entry.id);
              const collapsed = collapsible && !expanded;
              const { preview, hiddenLines } = collapsed
                ? collapseOutputPreview(text)
                : { preview: text, hiddenLines: 0 };

              return (
                <div className={`${entryClass(entry)} group relative pr-24`} key={entry.id}>
                  <span className="term-time mono">{entry.received_at}</span>
                  <div className="min-w-0 flex-1">
                    <span className="term-text">{preview}</span>
                    {collapsible && (
                      <div className="mt-1">
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          className="h-5 gap-1 px-1.5 text-[11px] text-[var(--accent)]"
                          onClick={() => toggleExpand(entry.id)}
                        >
                          {collapsed ? (
                            <>
                              <ChevronRight className="size-3" />
                              展开剩余 {hiddenLines} 行
                            </>
                          ) : (
                            <>
                              <ChevronDown className="size-3" />
                              收起长输出
                            </>
                          )}
                        </Button>
                      </div>
                    )}
                  </div>
                  <div className="absolute right-2 top-0.5 flex items-center gap-0.5 opacity-0 transition-opacity group-hover:opacity-100">
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-6 px-1.5 text-[11px]"
                      title="复制此条输出"
                      onClick={() => void copyText(text, "已复制该条输出")}
                    >
                      <Copy className="size-3" />
                    </Button>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-6 gap-1 px-1.5 text-[11px]"
                      title="附着到右侧 AI 副驾驶进行分析"
                      onClick={() => sendToAi(text, entry.command_line)}
                    >
                      <Sparkles className="size-3" />
                      AI
                    </Button>
                  </div>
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
        suggestions={suggestions}
        suggestionIndex={suggestionIndex}
        onPickSuggestion={pickSuggestion}
        historySearchOpen={historySearchOpen}
        historyQuery={historyQuery}
        historyMatches={historyMatches}
        onHistoryQueryChange={setHistoryQuery}
        onPickHistory={pickHistory}
        onCloseHistorySearch={() => {
          setHistorySearchOpen(false);
          inputRef.current?.focus();
        }}
        onChange={onInputChange}
        onKeyDown={onInputKeyDown}
        onSubmit={() => void submit()}
      />
    </section>
  );
}
