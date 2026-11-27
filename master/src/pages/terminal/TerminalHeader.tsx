// 终端头部：目标会话下拉 + 快捷命令 + 复制 / 清屏。
// 嵌入统一工作台时（embedded）隐藏「返回会话」，其余动作与独立页面完全一致。
import { Button } from "../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { IconTerminal } from "../../components/icons";
import { QUICK_COMMANDS } from "./terminalText";

/** 目标下拉项：只有 id 与展示名，来源由页面算好。 */
export interface TerminalHeaderOption {
  /** agent 短 id */
  id: string;
  /** 展示名，通常是主机名 */
  label: string;
}

/** 终端头部入参。 */
export interface TerminalHeaderProps {
  /** 当前目标；空串表示未选 */
  agentId: string;
  /** 可选目标 */
  options: readonly TerminalHeaderOption[];
  /** 会话列表同步失败原因 */
  sessionsError: string | null;
  /** 是否已选中真实会话 */
  canTask: boolean;
  /** 是否有一条命令正在执行 */
  pending: boolean;
  /** 是否内嵌在工作台里：隐藏返回按钮 */
  embedded: boolean;
  /** 目标是否由工作台一级标签固定：true 时隐藏目标下拉 */
  fixed?: boolean;
  /** 手动切换目标 */
  onSelectAgent: (id: string) => void;
  /** 返回会话列表 */
  onBack: () => void;
  /** 点快捷命令 */
  onQuickCommand: (command: string) => void;
  /** 复制全部输出 */
  onCopy: () => void;
  /** 清空本地缓冲 */
  onClear: () => void;
}

/** 渲染终端头部。 */
export function TerminalHeader({
  agentId,
  options,
  sessionsError,
  canTask,
  pending,
  embedded,
  fixed = false,
  onSelectAgent,
  onBack,
  onQuickCommand,
  onCopy,
  onClear,
}: TerminalHeaderProps) {
  return (
    <div className="panel-head">
      <div className="panel-title-group">
        <span className="panel-title">
          <IconTerminal className="i-14" /> 交互终端
        </span>
        {fixed ? null : (
          <label className="term-agent-picker">
            <span className="term-agent-label">目标</span>
            <Select
              value={agentId || undefined}
              onValueChange={onSelectAgent}
              disabled={options.length === 0}
            >
              <SelectTrigger
                className="h-6 max-w-[240px] border-0 bg-transparent px-1 text-[11.5px]"
                aria-label="选择目标会话"
              >
                <SelectValue placeholder="无可用会话" />
              </SelectTrigger>
              <SelectContent>
                {options.map((option) => (
                  <SelectItem key={option.id} value={option.id}>
                    {option.label} ({option.id})
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </label>
        )}
        {sessionsError ? (
          <span className="term-badge is-warn" title={sessionsError}>
            会话同步失败
          </span>
        ) : null}
      </div>
      <div className="panel-actions">
        {embedded ? null : (
          <Button variant="ghost" type="button" onClick={onBack}>
            ← 返回会话
          </Button>
        )}
        {QUICK_COMMANDS.map((item) => (
          <Button
            variant="ghost"
            key={item.label}
            type="button"
            disabled={!canTask || pending}
            onClick={() => onQuickCommand(item.command)}
          >
            {item.label}
          </Button>
        ))}
        <Button variant="ghost" type="button" onClick={onCopy}>
          复制
        </Button>
        <Button variant="ghost" type="button" onClick={onClear}>
          清屏
        </Button>
      </div>
    </div>
  );
}
