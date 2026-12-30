// 终端头部：标题 + 快捷命令 + 复制 / 清屏。
// 仅内嵌在工作台 Agent 二级标签中，目标由一级标签固定。
import { Button } from "../../components/ui/button";
import { PanelActions, PanelHeader, PanelTitle, PanelTitleGroup } from "../../components/ui/panel-header";
import { ActionMenu, ToolbarSelect } from "../../components/ui/toolbar";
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
    <PanelHeader className="px-4 py-3">
      <PanelTitleGroup>
        <PanelTitle>
          <IconTerminal className="i-14" /> 交互终端
        </PanelTitle>
        <ToolbarSelect
          value={selectedShell}
          options={shellOptions.map((option) => ({ value: option.program, label: option.label }))}
          onChange={onSelectShell}
          ariaLabel="原生 Shell 选择"
          title="切换原生 Shell"
          disabled={!canTask}
          className="min-w-[84px]"
        />
        {sessionsError ? (
          <span className="term-badge is-warn" title={sessionsError}>
            会话同步失败
          </span>
        ) : null}
      </PanelTitleGroup>
      <PanelActions>
        <ActionMenu
          label="快捷命令"
          items={quickCommands.map((item) => ({
            id: item.label,
            label: item.label,
            onSelect: () => onQuickCommand(item.command),
          }))}
          ariaLabel="快捷命令菜单"
          title="发送目标平台常用命令"
          align="right"
          disabled={!canTask || pending}
        />
        <Button variant="ghost" size="sm" type="button" onClick={onCopy}>
          复制
        </Button>
        <Button variant="ghost" size="sm" type="button" onClick={onClear}>
          清屏
        </Button>
      </PanelActions>
    </PanelHeader>
  );
}
