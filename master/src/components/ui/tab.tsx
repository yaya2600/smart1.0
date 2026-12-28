// shadcn 风格 TabButton：页签 / 分段控制共用的按钮样式（原 .ui-tab）。
import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "../../lib/utils";

/** 页签按钮样式变体。 */
export const tabVariants = cva(
  [
    "inline-flex items-center justify-center gap-1 h-7 px-[9px]",
    "border border-transparent rounded-sm bg-transparent",
    "text-text-3 text-xs font-semibold leading-none whitespace-nowrap cursor-pointer",
    "transition-colors hover:text-text disabled:opacity-45 disabled:cursor-not-allowed",
  ].join(" "),
  {
    variants: {
      active: {
        true: "bg-surface border-line text-accent-strong shadow-[var(--shadow-1)]",
        false: "",
      },
    },
    defaultVariants: { active: false },
  },
);

/** 页签按钮入参。 */
export interface TabButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>,
    VariantProps<typeof tabVariants> {}

/** 通用页签按钮；active 时额外挂 is-active，兼容现有页面按状态选择器写的特殊着色。 */
export function TabButton({ className, active, type = "button", ...props }: TabButtonProps) {
  return (
    <button
      type={type}
      data-slot="tab"
      className={cn(tabVariants({ active }), active && "is-active", className)}
      {...props}
    />
  );
}
