//! 输入框自动增高钩子：内容或容器宽度变化时，把高度调到夹紧后的自然高度。
//!
//! 量自然高度只有一种可靠做法：先写 `height: auto`，再读 `scrollHeight`。
//! 高度完全由本钩子命令式写入，不走 style 属性——两边都写会在重渲染时打架。
//! 父容器宽度变化会改变折行，所以额外按宽度重算；高度变化是自己写的，
//! 用宽度比对过滤掉，避免自激循环。

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { clampComposerHeight, composerNeedsScroll } from "./composerSize.ts";

/** 钩子返回值。 */
export interface ComposerAutoSize {
  /** 挂在输入框上的 ref。 */
  ref: React.RefObject<HTMLTextAreaElement>;
  /** 自然高度是否超过上限；为真时输入框内部滚动。 */
  overflowing: boolean;
}

/** 自动增高输入框。 */
export function useComposerAutoSize(value: string): ComposerAutoSize {
  const ref = useRef<HTMLTextAreaElement>(null);
  const [overflowing, setOverflowing] = useState(false);
  // 记录上次量到的宽度：只有宽度变了才重算，高度变化由本钩子自己写回。
  const widthRef = useRef(0);

  const resize = useCallback(() => {
    const element = ref.current;
    if (!element) return;
    element.style.height = "auto";
    const natural = element.scrollHeight;
    element.style.height = `${clampComposerHeight(natural)}px`;
    widthRef.current = element.clientWidth;
    setOverflowing(composerNeedsScroll(natural));
  }, []);

  // 用 layout effect：高度在绘制前定好，不会先闪一帧旧高度。
  useLayoutEffect(() => {
    resize();
  }, [value, resize]);

  useEffect(() => {
    const element = ref.current;
    const host = element?.parentElement;
    if (!element || !host) return;
    const observer = new ResizeObserver(() => {
      if (element.clientWidth === widthRef.current) return;
      resize();
    });
    observer.observe(host);
    return () => observer.disconnect();
  }, [resize]);

  return { ref, overflowing };
}
