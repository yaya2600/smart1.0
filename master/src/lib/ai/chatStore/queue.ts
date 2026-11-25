//! 排队指令：当前 run 未结束时收到的指令先存起来，终态后按顺序自动续发。
//!
//! 队列挂在会话上而不是组件里：切页、切会话、重启都要能恢复，所以读写都
//! 走 `updateConversation` 并立即落盘。队列只存文本，不存 provider / 模型：
//! 续发时按会话当时的设置解析，用户中途换模型也能生效。
//!
//! 上限 `AI_CHAT_QUEUE_LIMIT` 在入队处裁剪：满了丢最早一条，保证新指令一定
//! 能进来，同时防止 localStorage 被无限追加撑爆。

import { AI_CHAT_QUEUE_LIMIT } from "../chatState/constants.ts";
import { updateConversation } from "./mutate.ts";
import { activeConversation, findConversation } from "./state.ts";

/** 入队结果；false 表示空文本或会话已删除。 */
export function enqueuePrompt(conversationId: string, text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  return updateConversation(conversationId, (conversation) => ({
    ...conversation,
    // 超出上限时丢最早的：用户刚输入的一定要留下，旧的可以重打。
    queue: [...conversation.queue, trimmed].slice(-AI_CHAT_QUEUE_LIMIT),
  }));
}

/** 删除指定位置的排队指令；下标越界直接忽略。 */
export function removeQueued(index: number): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  if (index < 0 || index >= conversation.queue.length) return;
  updateConversation(conversation.id, (current) => ({
    ...current,
    queue: current.queue.filter((_, position) => position !== index),
  }));
}

/** 调整排队顺序；`to` 越界或与 `from` 相同时不做任何事。 */
export function moveQueued(from: number, to: number): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  const length = conversation.queue.length;
  if (from === to || from < 0 || from >= length || to < 0 || to >= length) return;
  updateConversation(conversation.id, (current) => {
    const queue = [...current.queue];
    const [moved] = queue.splice(from, 1);
    if (moved === undefined) return current;
    queue.splice(to, 0, moved);
    return { ...current, queue };
  });
}

/**
 * 取出队首指令并落盘；没有排队时返回 null。
 *
 * 先取再跑：即使启动失败，指令也已经从队列移除，避免同一条坏指令被反复
 * 重试。调用方负责在启动被拦截时把文本放回队首。
 */
export function takeNextQueued(conversationId: string): string | null {
  const conversation = findConversation(conversationId);
  if (conversation === null || conversation.queue.length === 0) return null;
  const [head, ...rest] = conversation.queue;
  updateConversation(conversationId, (current) => ({ ...current, queue: rest }));
  return head ?? null;
}

/** 清空当前会话的排队；队列本来就空时不提交，避免无意义重渲染。 */
export function clearQueue(): void {
  const conversation = activeConversation();
  if (conversation === null || conversation.queue.length === 0) return;
  updateConversation(conversation.id, (current) => ({ ...current, queue: [] }));
}
