// shadcn 风格 Switch：紧凑型布尔开关原语，供首页「仅在线」与设置页复用。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 开关原语入参。 */
export interface SwitchProps
  extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "onChange"> {
  /** 当前开启态。 */
  checked: boolean;
  /** 切换回调。 */
  onCheckedChange: (checked: boolean) => void;
  /** 开关尺寸：sm 用于工具条内联，default 用于表单行。 */
  size?: "sm" | "default";
}

/** 轻量无依赖 Switch 原语（遵循 ARIA role="switch"）。 */
export const Switch = React.forwardRef<HTMLButtonElement, SwitchProps>(function Switch(
  { checked, onCheckedChange, size = "default", className, disabled, ...props },
  ref,
) {
  const isSm = size === "sm";
  return (
    <button
      ref={ref}
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      data-slot="switch"
      data-state={checked ? "checked" : "unchecked"}
      onClick={() => onCheckedChange(!checked)}
      className={cn(
        "relative inline-flex shrink-0 cursor-pointer items-center rounded-full border border-transparent transition-colors outline-none",
        "focus-visible:ring-2 focus-visible:ring-ring/40 focus-visible:ring-offset-1 focus-visible:ring-offset-surface",
        "disabled:cursor-not-allowed disabled:opacity-50",
        isSm ? "h-[15px] w-[26px]" : "h-[18px] w-[32px]",
        checked ? "bg-primary" : "bg-[var(--track-off)]",
        className,
      )}
      {...props}
    >
      <span
        aria-hidden="true"
        className={cn(
          "pointer-events-none block rounded-full bg-surface shadow-[0_1px_2px_var(--knob-shadow)] transition-transform duration-150",
          isSm ? "size-[11px]" : "size-[14px]",
          checked ? (isSm ? "translate-x-[12px]" : "translate-x-[15px]") : "translate-x-[1px]",
        )}
      />
    </button>
  );
});
