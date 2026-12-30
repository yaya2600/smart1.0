// shadcn 风格 Badge：统一全站状态 / 类型 / 协议小胶囊。
// 颜色只使用 @theme inline 暴露的语义 token，页面通过 tone 选色调，不再各自写 CSS。
import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "../../lib/utils";

/** 徽章语义色调：success/warning/danger/info/neutral/muted 以及 Specter 专用 violet。 */
export const badgeVariants = cva(
  [
    "inline-flex flex-none items-center h-[19px] px-1.5 border border-transparent rounded-[4px]",
    "text-[11px] font-medium leading-none tracking-[0.01em] whitespace-nowrap",
  ].join(" "),
  {
    variants: {
      tone: {
        /** 成功 / 在线 / 运行中 */
        success: "bg-success-soft text-success border-[var(--green-line-2)]",
        /** 警告 / 等待 / 临期 */
        warning: "bg-warning-soft text-warning border-[var(--amber-line-2)]",
        /** 失败 / 异常 / 危险 */
        danger: "bg-danger-soft text-danger border-danger-line",
        /** 品牌蓝信息态 */
        info: "bg-accent-soft text-accent-strong border-accent-line",
        /** 中性灰白（默认） */
        neutral: "bg-surface-3 text-text-2 border-line",
        /** 弱化灰字 */
        muted: "bg-surface-3 text-text-3 border-line",
        /** Specter 家族专用紫色 */
        violet: "bg-[var(--violet-soft)] text-[var(--agent-specter)] border-[var(--violet-line)]",
      },
    },
    defaultVariants: { tone: "neutral" },
  },
);

/** 徽章色调字面量联合类型。 */
export type BadgeTone = NonNullable<VariantProps<typeof badgeVariants>["tone"]>;

/** 徽章入参。 */
export interface BadgeProps
  extends React.HTMLAttributes<HTMLSpanElement>,
    VariantProps<typeof badgeVariants> {}

/** 通用徽章组件。 */
export function Badge({ className, tone, ...props }: BadgeProps) {
  return (
    <span data-slot="badge" className={cn(badgeVariants({ tone }), className)} {...props} />
  );
}
