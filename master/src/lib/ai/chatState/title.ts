//! 会话标题的生成与压缩：单行、限长、可回退。

import { AI_CHAT_TITLE_LIMIT } from "./constants.ts";
import type { ChatTurn } from "./types.ts";

/**
 * 把任意标题压成单行并限制长度。
 *
 * 先取第一段非空行，再把连续空白折叠成单个空格，最后按 Unicode 字符
 * （而不是 UTF-16 码元）截断，避免把 emoji 截成半个代理对。
 * 空标题返回空串，由调用方决定回退文案。
 */
export function normalizeTitle(value: string): string {
  const line =
    value
      .split(/\r?\n/)
      .map((part) => part.trim())
      .find(Boolean) ?? "";
  const compact = line.replace(/\s+/g, " ");
  if (!compact) return "";
  const chars = Array.from(compact);
  return chars.length > AI_CHAT_TITLE_LIMIT ? `${chars.slice(0, AI_CHAT_TITLE_LIMIT).join("")}…` : compact;
}

/** 按首条指令生成会话标题；没有有效指令时返回「新会话」。 */
export function titleFromInstruction(instruction: string): string {
  return normalizeTitle(instruction) || "新会话";
}

/**
 * 从历史轮次里找第一条指令生成标题，适合旧版本数据迁移。
 *
 * 用「第一条非空指令」而不是第一条轮次，是因为早期版本可能先插入占位轮次；
 * 找不到任何指令时使用调用方给的 fallback。
 */
export function titleFromTurns(turns: ChatTurn[], fallback: string): string {
  const first = turns.find((turn) => turn.instruction.trim().length > 0);
  return first === undefined ? fallback : titleFromInstruction(first.instruction);
}
