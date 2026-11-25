//! 对话滚动锚定：贴底时自动跟随新内容，用户上翻后停止打扰。
//!
//! 抄 oh-scroll（OpenHands）的两条要点：
//! 1. 用 ResizeObserver 而不是「渲染后读 scrollHeight」——回调在布局之后，
//!    读到的是新高度，写 scrollTop 不会被旧的极限裁掉一截；
//! 2. 贴底与否只在滚动事件里更新，用 ref 存，不触发组件重渲染。
//!
//! 额外加了一个「回到底部」提示：长工具轨迹里上翻后能一键回到最新消息，
//! 这是 Vercel / Lobe 对话页的通用做法。

import { useCallback, useLayoutEffect, useEffect, useRef, useState, type RefObject } from "react";
import { isPinnedToBottom } from "./scrollMetrics.ts";

/** 滚动锚定的返回值。 */
export interface StickToBottom {
  /** 挂在滚动容器上（`overflow-y-auto` 那一层）。 */
  containerRef: RefObject<HTMLDivElement>;
  /** 挂在容器内的内容包裹层上；它变高就说明有新内容。 */
  contentRef: RefObject<HTMLDivElement>;
  /** 容器的 onScroll 处理。 */
  handleScroll: () => void;
  /** 立即滚到底部并恢复自动跟随。 */
  scrollToBottom: () => void;
  /** 是否显示「回到底部」提示（用户上翻且内容超出一屏时）。 */
  showJumpToBottom: boolean;
}

/**
 * @param resetKey 变化时强制回到底部（切换会话用）。首次挂载也会执行一次。
 */
export function useStickToBottom(resetKey?: unknown): StickToBottom {
  const containerRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const pinnedRef = useRef(true);
  const [showJumpToBottom, setShowJumpToBottom] = useState(false);

  const scrollToBottom = useCallback(() => {
    const element = containerRef.current;
    if (!element) return;
    pinnedRef.current = true;
    setShowJumpToBottom(false);
    element.scrollTop = element.scrollHeight;
  }, []);

  // 内容长高或变矮（流式 token、工具轨迹展开、代码块高亮）后跟着走。
  // 变矮也要贴底：折叠思考区后浏览器会把 scrollTop 裁到新极限，
  // 主动写到 scrollHeight 才不会停在半路。
  useEffect(() => {
    const container = containerRef.current;
    const content = contentRef.current;
    if (!container || !content) return;
    const observer = new ResizeObserver(() => {
      if (!pinnedRef.current) return;
      container.scrollTop = container.scrollHeight;
    });
    observer.observe(content);
    return () => observer.disconnect();
  }, []);

  // 切换会话：清零上翻状态并回到底部。用 layout effect 保证内容已排版。
  useLayoutEffect(() => {
    scrollToBottom();
  }, [resetKey, scrollToBottom]);

  const handleScroll = useCallback(() => {
    const element = containerRef.current;
    if (!element) return;
    const pinned = isPinnedToBottom(element);
    pinnedRef.current = pinned;
    // 内容不足一屏时没有「下方」，不弹提示。
    const scrollable = element.scrollHeight - element.clientHeight > 0;
    setShowJumpToBottom(!pinned && scrollable);
  }, []);

  return { containerRef, contentRef, handleScroll, scrollToBottom, showJumpToBottom };
}
