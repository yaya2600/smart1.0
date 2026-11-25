// shadcn/ui Input：36px 高、浅底、聚焦品牌蓝描边，与旧 .field input 观感一致。
// 用 forwardRef 而不是普通函数：首页搜索框要把引用交给页面的 Ctrl+K 聚焦逻辑
// （React 18 不会把 ref 透传给函数组件，直接写 ref 会丢引用并打印 ref 警告）。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 单行输入框；错误态由 aria-invalid 驱动（避免各页面自定义 is-invalid 类）。 */
export const Input = React.forwardRef<HTMLInputElement, React.ComponentProps<"input">>(function Input(
  { className, type, ...props },
  ref,
) {
  return (
    <input
      ref={ref}
      type={type}
      data-slot="input"
      className={cn(
        "flex h-9 w-full min-w-0 rounded-sm border border-line-strong bg-surface-2 px-[10px] py-1 text-[12px] text-text",
        "outline-none transition-colors placeholder:text-text-3",
        "focus-visible:border-primary focus-visible:bg-surface focus-visible:ring-[3px] focus-visible:ring-[rgba(31,111,217,.10)]",
        "disabled:cursor-not-allowed disabled:opacity-60",
        "aria-invalid:border-danger aria-invalid:bg-[#fffafa]",
        "file:mr-2 file:rounded-sm file:border-0 file:bg-surface-3 file:px-2 file:py-1 file:text-[11px] file:text-text-2",
        className,
      )}
      {...props}
    />
  );
});
