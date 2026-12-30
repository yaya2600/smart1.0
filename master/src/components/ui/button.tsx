// shadcn/ui Button：变体名与迁移前的 .btn-* 一一对应（primary/soft/ghost/danger/danger-soft），
// 这样旧代码里 className="btn btn-danger" 能机械替换成 variant="danger" 而不改变观感。
// 颜色全部来自 index.css 的语义 token（@theme inline 已把 --accent 等映射成 Tailwind 色）。
import * as React from "react";
import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "../../lib/utils";

/** 按钮外观变体：语义与旧 .btn-* 类相同，新增 link 供纯文字链接型按钮使用。 */
export const buttonVariants = cva(
  [
    "inline-flex shrink-0 items-center justify-center gap-[7px] whitespace-nowrap",
    "rounded-sm border border-transparent text-[12.5px] font-semibold",
    "transition-colors outline-none",
    "focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background",
    "disabled:pointer-events-none disabled:opacity-70",
    "[&_svg]:pointer-events-none [&_svg]:shrink-0",
  ].join(" "),
  {
    variants: {
      variant: {
        /** 主操作：品牌蓝实底（旧 btn-primary） */
        default:
          "bg-primary text-primary-foreground shadow-[0_1px_2px_var(--accent-ring)] hover:bg-accent-strong hover:border-accent-strong disabled:border-line disabled:bg-surface-3 disabled:text-text-3 disabled:shadow-none",
        /** 与 default 同义，保留旧类名口径，避免迁移时逐处判断 */
        primary:
          "bg-primary text-primary-foreground shadow-[0_1px_2px_var(--accent-ring)] hover:bg-accent-strong hover:border-accent-strong disabled:border-line disabled:bg-surface-3 disabled:text-text-3 disabled:shadow-none",
        /** 次级操作：白底柔描边（旧 btn-soft） */
        soft: "border-input bg-surface text-text-2 shadow-[var(--shadow-1)] hover:bg-surface-2 hover:text-text",
        /** 轻量操作：常态无框透明底，悬停浮出轻底色（消除全屏框套框） */
        ghost: "border-transparent bg-transparent text-text-2 hover:bg-surface-3 hover:text-text",
        /** 破坏性操作：红底白字（旧 btn-danger） */
        danger:
          "border-danger bg-danger text-[var(--danger-foreground)] hover:border-[var(--red-strong)] hover:bg-[var(--red-strong)]",
        /** 破坏性弱化：白底红字（旧 btn-danger-soft） */
        "danger-soft":
          "border-[var(--danger-ring-3)] bg-surface text-[var(--red-strong)] hover:border-[var(--red-strong)] hover:bg-[var(--danger-tint)]",
        /** 纯文字链接型 */
        link: "border-0 bg-transparent text-primary underline-offset-4 hover:underline",
      },
      size: {
        /** 默认 32px 高，利落现代桌面按钮 */
        default: "h-8 px-3 text-[12.5px] font-medium",
        /** 工具条标准 30px，与搜索框、下拉框、开关严格齐平 */
        sm: "h-[30px] px-2.5 text-xs font-medium",
        /** 方形图标按钮 30px */
        icon: "size-[30px] p-0",
        /** 紧凑方形图标按钮 26px */
        "icon-sm": "size-[26px] p-0",
      },
    },
    defaultVariants: { variant: "default", size: "default" },
  },
);

export interface ButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>, VariantProps<typeof buttonVariants> {
  /** true 时把样式下沉到唯一子元素（如 <a>），不额外包一层按钮。 */
  asChild?: boolean;
}

/** 统一按钮：页面禁止再写裸 <button> 与 .btn-* 类。
 * 用 forwardRef 暴露 DOM 引用——目录弹窗需要把焦点还给触发按钮。 */
export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { className, variant, size, asChild = false, ...props },
  ref,
) {
  const Component = asChild ? Slot : "button";
  return (
    <Component
      ref={ref}
      data-slot="button"
      className={cn(buttonVariants({ variant, size, className }))}
      {...props}
    />
  );
});
