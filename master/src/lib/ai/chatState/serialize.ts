//! 对话快照的序列化：裁剪数量、重写标题、清空待确认令牌。
//!
//! 落盘只保留「下次打开还能继续」所需的最小集合：会话 id、标题、轮次、
//! 指令、run id、状态与文本。发送中/停止中等本机按钮状态不持久化。

import {
  AI_CHAT_CONVERSATION_LIMIT,
  AI_CHAT_STORAGE_VERSION,
  AI_CHAT_TURN_LIMIT,
} from "./constants.ts";
import { normalizeTitle, titleFromTurns } from "./title.ts";
import type { AiConversation, ChatTurn, PersistedAiChat } from "./types.ts";

/**
 * 复制一轮状态并清空待确认令牌。
 *
 * 待确认 token 是一次性凭证，重启后必然失效；写进 localStorage 既没用
 * 又扩大泄露面，所以任何落盘路径都先过这一层。
 */
function sanitizeTurn(turn: ChatTurn): ChatTurn {
  return {
    ...turn,
    state: {
      ...turn.state,
      pending: null,
    },
  };
}

/**
 * 序列化对话快照。
 *
 * 只保存恢复界面和模型上下文真正需要的字段；本机按钮状态（sending /
 * stopping / 模型可用性）不落盘，下次打开重新探测即可。
 *
 * 裁剪规则：会话与轮次都保留最新的 N 条（slice 从尾部取），旧数据先丢，
 * 保证活跃上下文优先。activeId 失效时回落到最后一条会话，避免刷新后
 * 右侧内容区空白。
 */
export function serializeAiChat(activeId: string, conversations: AiConversation[]): string {
  const kept = conversations.slice(
    Math.max(0, conversations.length - AI_CHAT_CONVERSATION_LIMIT),
  );
  const sanitized = kept.map((conversation) => ({
    ...conversation,
    // 标题可能被用户清空：重新从指令推导，列表里不留空标题。
    title: normalizeTitle(conversation.title) || titleFromTurns(conversation.turns, "新会话"),
    turns: conversation.turns
      .slice(Math.max(0, conversation.turns.length - AI_CHAT_TURN_LIMIT))
      .map(sanitizeTurn),
  }));
  // 选中的会话可能刚好被裁剪掉，此时回落到最后一条，保证 activeId 一定存在。
  const effectiveActive = sanitized.some((conversation) => conversation.id === activeId)
    ? activeId
    : (sanitized[sanitized.length - 1]?.id ?? "");
  return JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: effectiveActive,
    conversations: sanitized,
  } satisfies PersistedAiChat);
}