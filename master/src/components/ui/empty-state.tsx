// shadcn 风格 EmptyState：列表 / 日志 / 远端面板空结果与加载失败共用的统一空态。
// 结构固定为：圆形图标底 + 标题 + 说明 + 可选动作组，保证各页面字号、间距与配色一致。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 通用空态入参；也兼容旧调用方直接把子节点当内容传入。 */
export interface EmptyStateProps extends Omit<React.HTMLAttributes<HTMLDivElement>, "title"> {
  /** 图标节点（通常为 i-20 的 Lucide 图标） */
  icon?: React.ReactNode;
  /** 主标题 */
  title?: React.ReactNode;
  /** 说明文案 */
  description?: React.ReactNode;
  /** 操作按钮组 */
  actions?: React.ReactNode;
  /** 错误态：图标底与标题切到危险红 */
  isError?: boolean;
  /** 表格空态：默认隐藏，由 .table-wrap.is-empty 父级显示（旧 .empty 语义） */
  table?: boolean;
}

/** 通用空态容器。 */
export function EmptyState({
  className,
  icon,
  title,
  description,
  actions,
  isError = false,
  table = false,
  children,
  ...props
}: EmptyStateProps) {
  return (
    <div
      data-slot="empty-state"
      role="status"
      className={cn(
        "flex-col items-center text-center",
        table
          ? "hidden h-full min-h-[246px] justify-start gap-1.5 px-[26px] pb-[26px] pt-[12vh]"
          : "flex flex-1 justify-center gap-2 p-6",
        className,
      )}
      {...props}
    >
      {icon ? (
        <span
          className={cn(
            "mb-2 grid size-16 flex-none place-items-center rounded-full",
            isError ? "bg-[var(--red-soft-4)] text-danger-strong" : "bg-accent-soft text-primary",
          )}
        >
          {icon}
        </span>
      ) : null}
      {title ? (
        <h3
          className={cn(
            "m-0 text-xl font-semibold leading-[1.35]",
            isError ? "text-danger-strong" : "text-text",
          )}
        >
          {title}
        </h3>
      ) : null}
      {description ? (
        <p
          className={cn(
            "m-0 text-xs leading-[1.6] text-text-2",
            isError ? "max-w-[560px] [overflow-wrap:anywhere]" : "max-w-[460px]",
          )}
        >
          {description}
        </p>
      ) : null}
      {actions ? <div className="mt-3.5 flex items-center gap-2">{actions}</div> : null}
      {children}
    </div>
  );
}
