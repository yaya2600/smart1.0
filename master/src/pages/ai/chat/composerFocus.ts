//! 聚焦 AI 输入框的小工具。
//!
//! 输入框在整个应用里只有一处，用固定 id 定位比逐层传 ref 更省事。
//! 写到草稿后调用，下一次动画帧里再把焦点和光标放到末尾，
//! 保证 React 已经把新值提交到 DOM。

/** 输入框的固定 id；Composer 与这里共用同一个常量。 */
export const AI_COMPOSER_INPUT_ID = "ai-composer-input";

/** 把焦点移到输入框末尾；元素不存在时静默跳过。 */
export function focusAiComposer(): void {
  requestAnimationFrame(() => {
    const input = document.getElementById(AI_COMPOSER_INPUT_ID);
    if (!(input instanceof HTMLTextAreaElement)) return;
    input.focus();
    // 光标放末尾，用户接着删改比放开头更顺手。
    input.setSelectionRange(input.value.length, input.value.length);
  });
}
