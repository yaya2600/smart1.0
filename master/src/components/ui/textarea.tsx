// shadcn/ui Textarea：与 Input 共用描边与聚焦光晕，默认 80px 高。
// 用 forwardRef 而不是普通函数：输入区需要拿真实元素量高度做自动增高（React 18 不会把 ref 透传给函数组件）。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 多行输入框；代码类编辑由页面自行加 font-mono。 */
export const Textarea = React.forwardRef<HTMLTextAreaElement, React.ComponentProps<"textarea">>(
  function Textarea({ className, ...props }, ref) {
    return (
      <textarea
        ref={ref}
        data-slot="textarea"
        className={cn(
          "flex min-h-[80px] w-full rounded-sm border border-input bg-surface-2 px-[10px] py-2 text-[12px] text-text",
          "outline-none transition-colors placeholder:text-text-3",
          "focus-visible:border-primary focus-visible:bg-surface focus-visible:ring-[3px] focus-visible:ring-[var(--accent-tint)]",
          "disabled:cursor-not-allowed disabled:opacity-60",
          "aria-invalid:border-danger aria-invalid:bg-[var(--red-soft-2)]",
          className,
        )}
        {...props}
      />
    );
  },
);
