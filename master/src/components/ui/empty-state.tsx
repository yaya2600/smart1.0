// shadcn 风格 EmptyState：列表 / 日志 / 远端面板空结果提示共用的居中容器。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 通用空态容器；尺寸、间距与图标等细节由页面 className 追加。 */
export function EmptyState({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      data-slot="empty-state"
      className={cn("flex flex-col items-center justify-center text-center", className)}
      {...props}
    />
  );
}
