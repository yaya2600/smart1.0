//! 排队指令的解析：只收非空字符串，并按上限裁剪。
//!
//! 从 parse.ts 拆出来是为了给会话解析留行数余量；这里只做数组收敛，
//! 不含任何状态机语义，单独成文件也便于单测。

import { AI_CHAT_QUEUE_LIMIT } from "./constants.ts";

/** 解析排队指令：只收非空字符串，超限保留最新 AI_CHAT_QUEUE_LIMIT 条。 */
export function parseQueue(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const kept = value
    .filter((item): item is string => typeof item === "string" && item.trim().length > 0)
    .map((item) => item.trim());
  return kept.slice(Math.max(0, kept.length - AI_CHAT_QUEUE_LIMIT));
}
