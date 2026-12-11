// 终端头部：标题 + 快捷命令 + 复制 / 清屏。
// 仅内嵌在工作台 Agent 二级标签中，目标由一级标签固定。
import { Button } from "../../components/ui/button";
import { IconTerminal } from "../../components/icons";

/** 可选原生 Shell 项。 */
export interface ShellOption {
  /** 按钮展示名（如 CMD / PowerShell / sh / bash）。 */
  label: string;
  /** 下发给后端 `Program` 的原生 Shell 路径。 */
  program: string;
}

/** 终端头部入参。 */
export interface TerminalHeaderProps {
  /** 会话列表同步失败原因 */
  sessionsError: string | null;
  /** 是否已选中真实会话 */
  canTask: boolean;
  /** 是否有一条命令正在执行 */
  pending: boolean;
  /** 当前目标平台可选的原生 Shell 列表 */
  shellOptions: readonly ShellOption[];
  /** 当前选中的原生 Shell 路径 */
  selectedShell: string;
  /** 切换原生 Shell */
  onSelectShell: (program: string) => void;
  /** 按目标平台提供的快捷命令列表 */
  quickCommands: readonly { label: string; command: string }[];
  /** 点快捷命令 */
  onQuickCommand: (command: string) => void;
  /** 复制全部输出 */
  onCopy: () => void;
  /** 清空本地缓冲 */
  onClear: () => void;
}

/** 渲染终端头部。 */
export function TerminalHeader({
  sessionsError,
  canTask,
  pending,
  shellOptions,
  selectedShell,
  onSelectShell,
  quickCommands,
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
        <div className="flex items-center gap-0.5 rounded-md border border-[var(--border)] p-0.5" role="group" aria-label="原生 Shell 选择">
          {shellOptions.map((option) => (
            <Button
              key={option.program}
              type="button"
              size="sm"
              variant={selectedShell === option.program ? "soft" : "ghost"}
              className="h-5 px-2 text-[11px]"
              disabled={!canTask}
              onClick={() => onSelectShell(option.program)}
              title={`切换原生 Shell 为 ${option.program}`}
            >
              {option.label}
            </Button>
          ))}
        </div>
        {sessionsError ? (
          <span className="term-badge is-warn" title={sessionsError}>
            会话同步失败
          </span>
        ) : null}
      </div>
      <div className="panel-actions">
        {quickCommands.map((item) => (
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
