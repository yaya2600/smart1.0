//! 仓库的写入通道：会话与轮次的替换都必须经过这里。
//!
//! 单独成文件是为了让 `actions.ts`、`conversations.ts`、`bridge.ts` 都能改状态
//! 而不互相 import，避免循环依赖。`persist` 参数控制是否立刻落盘：流式 token
//! 只刷新界面，状态跃迁和终态才写 localStorage。

import type { AiConversation, ChatTurn } from "../chatState/types.ts";
import { commit, getConversations, setConversations } from "./state.ts";

/**
 * 替换指定会话；找不到时保持原状态，避免异步回包误建已删除会话。
 *
 * @param persist 是否立即写 localStorage；高频增量传 false
 * @returns 是否命中目标会话
 */
export function updateConversation(
  conversationId: string,
  update: (conversation: AiConversation) => AiConversation,
  persist: boolean = true,
): boolean {
  let found = false;
  setConversations(
    getConversations().map((conversation) => {
      if (conversation.id !== conversationId) return conversation;
      found = true;
      return update(conversation);
    }),
  );
  if (!found) return false;
  commit(persist);
  return true;
}

/**
 * 替换指定轮次；时间戳可由服务端快照覆盖，便于列表显示最近活动。
 *
 * @param updatedAtMs 覆盖会话更新时间；缺省取当前时间
 * @param persist 是否立即写 localStorage
 */
export function updateTurn(
  conversationId: string,
  turnId: string,
  update: (turn: ChatTurn) => ChatTurn,
  updatedAtMs?: number,
  persist: boolean = true,
): void {
  updateConversation(
    conversationId,
    (conversation) => ({
      ...conversation,
      turns: conversation.turns.map((turn) => (turn.id === turnId ? update(turn) : turn)),
      updatedAtMs: updatedAtMs ?? Date.now(),
    }),
    persist,
  );
}
