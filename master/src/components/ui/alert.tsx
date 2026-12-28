// shadcn 风格 Alert：顶部告警条（刷新失败/读取失败等提示），统一使用告警色 token。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 通用告警条组件；role 由调用方按场景传入（alert / note）。 */
export function Alert({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      data-slot="alert"
      className={cn(
        "flex-none flex items-center gap-2 px-[18px] py-2",
        "bg-[var(--amber-bg-2)] border-b border-[var(--amber-line-3)]",
        "text-[12px] text-[var(--amber-text-3)] [overflow-wrap:anywhere]",
        "[&_svg]:flex-none [&_svg]:text-[var(--amber-icon-2)]",
        "max-[760px]:px-[13px]",
        className,
      )}
      {...props}
    />
  );
}
