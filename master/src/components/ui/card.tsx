// shadcn 风格 Card：统一卡片表面（描边、圆角、底色），布局由调用方 className 补充。
import * as React from "react";
import { cn } from "../../lib/utils";

/** 卡片允许渲染的语义标签，保持 HTML 语义同时复用同一套表面样式。 */
export type CardTag = "div" | "article" | "section";

/** 卡片入参。 */
export interface CardProps extends React.HTMLAttributes<HTMLElement> {
  /** 渲染标签，默认 div。 */
  as?: CardTag;
}

/** 通用卡片表面组件。 */
export function Card({ as: Tag = "div", className, ...props }: CardProps) {
  return React.createElement(Tag, {
    "data-slot": "card",
    className: cn("rounded-md border border-line bg-surface", className),
    ...props,
  });
}
