// 统一面板页头：把历史 .panel-head / .panel-title-group / .panel-title / .panel-actions / .search-box
// 收敛为 Tailwind + 语义 token 的本地原语，新页面与已迁移页面统一使用，避免每页写覆盖选择器。
import type { HTMLAttributes, ReactNode } from "react";
import { cn } from "../../lib/utils";

/** 面板头根节点入参。 */
export interface PanelHeaderProps extends HTMLAttributes<HTMLDivElement> {
  /** 子内容（通常为 PanelTitleGroup + PanelActions / 工具区） */
  children: ReactNode;
}

/** 面板头：单行左右排布，窄屏自动折行。 */
export function PanelHeader({ className, children, ...props }: PanelHeaderProps) {
  return (
    <div
      data-slot="panel-header"
      className={cn(
        "flex-none flex items-center justify-between gap-2 flex-nowrap min-h-11 px-4 py-1 border-b border-line max-[760px]:flex-wrap max-[760px]:px-3 max-[760px]:py-2",
        className,
      )}
      {...props}
    >
      {children}
    </div>
  );
}

/** 左侧标题 + 页签/筛选组。 */
export function PanelTitleGroup({ className, children, ...props }: PanelHeaderProps) {
  return (
    <div
      className={cn(
        "flex items-center gap-4 flex-nowrap min-w-0 max-[760px]:w-full max-[760px]:justify-between max-[760px]:gap-2.5 max-[760px]:flex-wrap",
        className,
      )}
      {...props}
    >
      {children}
    </div>
  );
}

/** 面板标题：图标 + 13px 粗体标题。 */
export function PanelTitle({
  className,
  children,
  ...props
}: HTMLAttributes<HTMLSpanElement> & { children: ReactNode }) {
  return (
    <span
      className={cn(
        "inline-flex items-center gap-[7px] text-[13px] font-[650] text-navy whitespace-nowrap [&_.od-icon]:text-primary",
        className,
      )}
      {...props}
    >
      {children}
    </span>
  );
}

/** 右侧操作组：贴右排布，窄屏折行。 */
export function PanelActions({ className, children, ...props }: PanelHeaderProps) {
  return (
    <div
      className={cn(
        "flex items-center justify-end gap-1.5 flex-1 min-w-0 flex-nowrap max-[760px]:flex-wrap max-[760px]:w-full max-[760px]:justify-start [&_[data-slot=select-trigger]]:flex-none",
        className,
      )}
      {...props}
    >
      {children}
    </div>
  );
}

/** 面板内搜索框容器：统一 30px 高、与按钮/下拉框严格齐平。 */
export function PanelSearch({ className, children, ...props }: PanelHeaderProps) {
  return (
    <div
      className={cn(
        "flex items-center gap-1.5 w-[170px] h-[30px] px-2.5 bg-surface-2 border border-input rounded-sm transition-colors",
        "focus-within:border-primary/60 focus-within:bg-surface focus-within:ring-2 focus-within:ring-primary/15",
        "[&_.od-icon]:text-text-3 [&_.od-icon]:transition-colors focus-within:[&_.od-icon]:text-text",
        "[&_input]:flex-1 [&_input]:min-w-0 [&_input]:h-full [&_input]:border-0 [&_input]:p-0 [&_input]:outline-0 [&_input]:bg-transparent [&_input]:text-xs [&_input]:text-text",
        "[&_input:focus]:border-transparent [&_input:focus]:bg-transparent [&_input:focus]:shadow-none [&_input:focus]:ring-0 [&_input:focus]:outline-0",
        "[&_input::placeholder]:text-text-3",
        className,
      )}
      {...props}
    >
      {children}
    </div>
  );
}
