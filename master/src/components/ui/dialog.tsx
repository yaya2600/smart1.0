// shadcn/ui Dialog（Radix 实现）。迁移前每个弹窗都手写遮罩 + 监听 Esc，
// 换到这里后：焦点陷阱、Esc 关闭、遮罩点击关闭、滚动锁都由 Radix 负责。
// 注意：使用方不要再自己写 useEffect(Escape)，否则一次按键会触发两次关闭。
import * as React from "react";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { X } from "lucide-react";
import { cn } from "../../lib/utils";

/** 根节点：受控用 open/onOpenChange。 */
const Dialog = DialogPrimitive.Root;
/** 触发器：点击后打开。s asChild 用于把样式下沉到自定义按钮。 */
const DialogTrigger = DialogPrimitive.Trigger;
/** 关闭按钮：任意位置主动关窗。 */
const DialogClose = DialogPrimitive.Close;
const DialogPortal = DialogPrimitive.Portal;

/** 半透明遮罩：点击遮罩是否关闭由 Content 的 onPointerDownOutside 控制。 */
function DialogOverlay({ className, ...props }: React.ComponentProps<typeof DialogPrimitive.Overlay>) {
  return (
    <DialogPrimitive.Overlay
      data-slot="dialog-overlay"
      className={cn(
        "fixed inset-0 z-50 bg-[var(--scrim-dialog)] backdrop-blur-[2px]",
        "data-[state=open]:animate-in data-[state=open]:fade-in-0",
        className,
      )}
      {...props}
    />
  );
}

/** 弹窗主体：默认居中、最大宽度由调用方用 className 覆盖。 */
function DialogContent({
  className,
  children,
  showCloseButton = true,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Content> & {
  /** 右上角是否显示关闭图标；富内容弹窗想自定头部时可关掉。 */
  showCloseButton?: boolean;
}) {
  return (
    <DialogPortal>
      <DialogOverlay />
      <DialogPrimitive.Content
        data-slot="dialog-content"
        className={cn(
          "fixed top-1/2 left-1/2 z-50 grid w-full max-w-lg -translate-x-1/2 -translate-y-1/2 gap-3",
          "rounded-lg border border-line bg-surface p-5 text-text shadow-[var(--shadow-pop)] outline-none",
          className,
        )}
        {...props}
      >
        {children}
        {showCloseButton && (
          <DialogPrimitive.Close
            className="absolute top-3.5 right-3.5 rounded-sm p-1 text-text-3 transition-colors hover:bg-surface-2 hover:text-text focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
            aria-label="关闭"
          >
            <X className="size-4" />
          </DialogPrimitive.Close>
        )}
      </DialogPrimitive.Content>
    </DialogPortal>
  );
}

/** 头部：标题 + 说明的纵向容器。 */
function DialogHeader({ className, ...props }: React.ComponentProps<"div">) {
  return <div
    data-slot="dialog-header"
    className={cn("grid gap-1 pr-7 pb-3 border-b border-line", className)}
    {...props}
  />;
}

/** 底部按钮条：右对齐，窄屏自动换行。 */
function DialogFooter({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn("flex flex-wrap items-center justify-end gap-2 pt-3 border-t border-line", className)}
      {...props}
    />
  );
}

/** 标题：Radix 会把它登记为 aria-labelledby 的目标。 */
function DialogTitle({ className, ...props }: React.ComponentProps<typeof DialogPrimitive.Title>) {
  return (
    <DialogPrimitive.Title
      data-slot="dialog-title"
      className={cn("text-base font-semibold leading-6 text-text", className)}
      {...props}
    />
  );
}

/** 说明文字：Radix 会登记为 aria-describedby。 */
function DialogDescription({
  className,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Description>) {
  return (
    <DialogPrimitive.Description
      data-slot="dialog-description"
      className={cn("text-[12.5px] leading-relaxed text-text-2", className)}
      {...props}
    />
  );
}

export {
  Dialog,
  DialogTrigger,
  DialogClose,
  DialogPortal,
  DialogOverlay,
  DialogContent,
  DialogHeader,
  DialogFooter,
  DialogTitle,
  DialogDescription,
};
