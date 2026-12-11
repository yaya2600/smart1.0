// 终端输入行（WP-4.1）：支持 Tab 命令补全弹层、Ctrl+R 历史模糊搜索条与执行按钮。
// 所有控件使用 shadcn/ui 原语，不向 index.css 新增全局样式。
import { useEffect, useRef, type KeyboardEvent, type RefObject } from "react";
import { Search, X } from "lucide-react";
import { Input } from "../../components/ui/input";
import { Button } from "../../components/ui/button";
import type { AgentCommandSuggestion } from "../../lib/agentTerminalAssist";

/** 输入行入参。 */
export interface TerminalFooterProps {
  /** 受控输入值 */
  input: string;
  /** 输入框引用：页面挂载时聚焦、清屏后回焦 */
  inputRef: RefObject<HTMLInputElement>;
  /** 是否已有可用目标 */
  hasTarget: boolean;
  /** 是否有一条命令正在执行 */
  pending: boolean;
  /** 当前自动补全候选列表 */
  suggestions: readonly AgentCommandSuggestion[];
  /** 当前高亮的补全候选下标 */
  suggestionIndex: number;
  /** 选中某条补全候选 */
  onPickSuggestion: (command: string) => void;
  /** Ctrl+R 历史搜索条是否打开 */
  historySearchOpen: boolean;
  /** 历史搜索关键字 */
  historyQuery: string;
  /** 历史搜索命中列表 */
  historyMatches: readonly string[];
  /** 更新历史搜索关键字 */
  onHistoryQueryChange: (value: string) => void;
  /** 选中某条历史搜索结果 */
  onPickHistory: (command: string) => void;
  /** 关闭历史搜索条 */
  onCloseHistorySearch: () => void;
  /** 输入变化 */
  onChange: (value: string) => void;
  /** 回车 / Tab / 上下键 */
  onKeyDown: (event: KeyboardEvent<HTMLInputElement>) => void;
  /** 下发当前输入 */
  onSubmit: () => void;
}

/** 渲染终端输入行（含补全弹层与 Ctrl+R 历史搜索条）。 */
export function TerminalFooter({
  input,
  inputRef,
  hasTarget,
  pending,
  suggestions,
  suggestionIndex,
  onPickSuggestion,
  historySearchOpen,
  historyQuery,
  historyMatches,
  onHistoryQueryChange,
  onPickHistory,
  onCloseHistorySearch,
  onChange,
  onKeyDown,
  onSubmit,
}: TerminalFooterProps) {
  const historyInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (historySearchOpen) {
      historyInputRef.current?.focus();
    }
  }, [historySearchOpen]);

  return (
    <div className="relative">
      {historySearchOpen && (
        <div
          className="border-t border-[var(--border)] bg-[var(--surface-subtle)] px-3 py-2"
          role="search"
          aria-label="历史命令模糊搜索"
        >
          <div className="flex items-center gap-2">
            <Search className="size-3.5 text-[var(--text-muted)]" />
            <Input
              ref={historyInputRef}
              value={historyQuery}
              onChange={(event) => onHistoryQueryChange(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Escape") {
                  event.preventDefault();
                  onCloseHistorySearch();
                } else if (event.key === "Enter" && historyMatches.length > 0) {
                  event.preventDefault();
                  onPickHistory(historyMatches[0]);
                }
              }}
              placeholder="输入关键字搜索历史命令（回车采用 / Esc 取消）…"
              className="h-7 flex-1 text-xs"
            />
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 w-7 p-0"
              onClick={onCloseHistorySearch}
              title="关闭历史搜索"
            >
              <X className="size-3.5" />
            </Button>
          </div>
          {historyMatches.length > 0 ? (
            <div className="mt-1.5 flex max-h-32 flex-col gap-0.5 overflow-y-auto">
              {historyMatches.map((cmd) => (
                <Button
                  key={cmd}
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 justify-start px-2 font-mono text-xs"
                  onClick={() => onPickHistory(cmd)}
                >
                  {cmd}
                </Button>
              ))}
            </div>
          ) : (
            <p className="mt-1 text-xs text-[var(--text-muted)]">没有匹配的历史命令</p>
          )}
        </div>
      )}

      {!historySearchOpen && suggestions.length > 0 && (
        <div
          className="absolute bottom-full left-3 right-3 z-20 mb-1 max-h-44 overflow-y-auto rounded-md border border-[var(--border)] bg-[var(--surface)] p-1 shadow-md"
          role="listbox"
          aria-label="命令补全建议"
        >
          {suggestions.map((item, idx) => (
            <Button
              key={`${item.source}:${item.command}`}
              type="button"
              variant={idx === suggestionIndex ? "soft" : "ghost"}
              size="sm"
              className="h-7 w-full justify-between px-2 text-xs"
              onMouseDown={(event) => {
                // 防止按钮抢走焦点导致输入框失焦闪关弹层。
                event.preventDefault();
                onPickSuggestion(item.command);
              }}
            >
              <span className="truncate font-mono">{item.command}</span>
              <span className="ml-3 shrink-0 text-[11px] text-[var(--text-muted)]">
                {item.description}
              </span>
            </Button>
          ))}
        </div>
      )}

      <div className="term-foot">
        <span className="term-prompt mono">›</span>
        <Input
          ref={inputRef}
          className="term-input"
          value={input}
          placeholder={hasTarget ? "输入命令后回车（Tab 补全 · Ctrl+R 搜历史）" : "请先选择会话"}
          disabled={!hasTarget}
          onChange={(event) => onChange(event.target.value)}
          onKeyDown={onKeyDown}
          spellCheck={false}
          autoComplete="off"
        />
        <Button
          variant="primary"
          type="button"
          disabled={!hasTarget || pending || !input.trim()}
          onClick={onSubmit}
        >
          {pending ? "执行中…" : "执行"}
        </Button>
      </div>
    </div>
  );
}
