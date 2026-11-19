// shadcn/ui Textarea：与 Input 共用描边与聚焦光晕，默认 80px 高。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 多行输入框；代码类编辑由页面自行加 font-mono。 */
export function Textarea({ className, ...props }: React.ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        "flex min-h-[80px] w-full rounded-sm border border-line-strong bg-surface-2 px-[10px] py-2 text-[12px] text-text",
        "outline-none transition-colors placeholder:text-text-3",
        "focus-visible:border-primary focus-visible:bg-surface focus-visible:ring-[3px] focus-visible:ring-[rgba(31,111,217,.10)]",
        "disabled:cursor-not-allowed disabled:opacity-60",
        "aria-invalid:border-danger aria-invalid:bg-[#fffafa]",
        className,
      )}
      {...props}
    />
  );
}
