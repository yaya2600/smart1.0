//! 2600 输入通道的「键盘意图」判定：一次 keydown 该发文本还是虚拟键。
//!
//! 单独成文件的原因：这是纯策略，不依赖 DOM 也不依赖 React，node 单测可以
//! 直接构造 `{code, key, ctrlKey, metaKey, altKey}` 断言结果；采集层的 hook
//! 只负责把判定结果接到事件与发送队列上。
//!
//! 与 Rust 端的分工：文本事件按 UTF-16 上屏（Specter）或 keysym 上屏（Phantom），
//! 虚拟键事件走 SendInput / XTest。中文、符号、大小写一律走文本，
//! 方向、编辑键、修饰键与 Ctrl 组合键一律走虚拟键。

import { codeToVk } from "./screenInputKeys";

/**
 * 一次 keydown 的语义判定结果。
 *
 * `text` 走 Unicode 文本事件，`key` 走虚拟键事件，`null` 表示未收录、直接忽略。
 */
export type KeyDownIntent = { kind: "text"; text: string } | { kind: "key"; vk: number } | null;

/**
 * 判定一次 keydown 该发文本还是虚拟键。
 *
 * 规则：
 * 1. 输入法死键（`Dead`）交给 composition 处理，避免把重音符号拆成两次按键；
 * 2. 没有 Ctrl/Meta/Alt 且是单个可打印字符 → 文本；
 * 3. 其余能映射到 VK 的键（方向、退格、回车、修饰键、快捷键组合）→ 虚拟键；
 * 4. 未收录的键（输入法组合键、厂商自定义键）→ 忽略。
 *
 * @param event 只取参与判定的字段，便于 node 单测直接构造
 */
export function resolveKeyDown(event: {
  code: string;
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
}): KeyDownIntent {
  // Dead 是输入法死键（例如先按重音再按字母），最终文本由 compositionend 给出
  if (event.key === "Dead") return null;
  const isPlain = !event.ctrlKey && !event.metaKey && !event.altKey;
  // 按码点计数：emoji 之类由两个 UTF-16 单元组成，length === 2 但只有一个字符
  const isSingleChar = [...event.key].length === 1;
  if (isPlain && isSingleChar) return { kind: "text", text: event.key };
  const vk = codeToVk(event.code);
  if (vk === null) return null;
  return { kind: "key", vk };
}
