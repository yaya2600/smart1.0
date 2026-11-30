// 终端头部：标题 + 快捷命令 + 复制 / 清屏。
// 仅内嵌在工作台 Agent 二级标签中，目标由一级标签固定。
import { Button } from "../../components/ui/button";
import { IconTerminal } from "../../components/icons";
import { QUICK_COMMANDS } from "./terminalText";

/** 终端头部入参。 */
export interface TerminalHeaderProps {
  /** 会话列表同步失败原因 */
  sessionsError: string | null;
  /** 是否已选中真实会话 */
  canTask: boolean;
  /** 是否有一条命令正在执行 */
  pending: boolean;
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
        {sessionsError ? (
          <span className="term-badge is-warn" title={sessionsError}>
            会话同步失败
          </span>
        ) : null}
      </div>
      <div className="panel-actions">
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
