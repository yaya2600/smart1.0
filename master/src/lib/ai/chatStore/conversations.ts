//! 会话列表动作：草稿、供应商/模型选择、新建、切换、删除、重命名。
//!
//! 所有函数都在当前会话上操作；返回值用于界面判断是否命中（删除被拒绝、
//! 重命名标题为空等），失败时不会留下半截状态。

import { AI_CHAT_CONVERSATION_LIMIT, titleFromInstruction } from "../chatState/index.ts";
import { resolveModel, resolveProvider } from "../runNormalize.ts";
import { createConversation, DEFAULT_CONVERSATION_TITLE } from "./model.ts";
import { updateConversation } from "./mutate.ts";
import { trimForLimit } from "./persist.ts";
import {
  activeConversation,
  commit,
  conversationBusy,
  findConversation,
  getActiveId,
  getAiInfo,
  getConversations,
  resumingIds,
  setActiveId,
  setConversations,
} from "./state.ts";

/** 更新当前会话的输入框草稿并立即持久化，切页或重启后仍在。 */
// 草稿是「当前会话」的属性，不是全局输入框状态；
// 切换会话时各自保留自己的草稿。
// 每次输入都会走到这里，写入只改当前会话的一个字段，其它会话原样保留。
export function setAiChatInput(value: string): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  updateConversation(conversation.id, (current) => ({ ...current, input: value }));
}

/**
 * 把一段文本追加到当前草稿末尾，用于「引用」这类不覆盖用户输入的动作。
 *
 * 空草稿直接放片段；已有草稿用空行隔开，避免两段话黏成一句。
 */
export function appendAiChatInput(fragment: string): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  const current = conversation.input.trimEnd();
  setAiChatInput(current.length === 0 ? fragment : `${current}\n\n${fragment}`);
}
/** 更新当前会话使用的供应商；模型自动回落到该供应商的默认值。 */
// 供应商变更后模型必须重新解析：旧模型名很可能不在新供应商的列表里，
// 这里统一回落到默认模型，避免发出一个后端不认识的组合。
// providerId 非法时直接返回，不产生半截状态。
// 供应商与模型共用同一条更新路径：换供应商必然连带重算模型。
export function setConversationProvider(providerId: string): void {
  const conversation = activeConversation();
  const provider = getAiInfo()?.providers.find((item) => item.id === providerId) ?? null;
  if (conversation === null || provider === null) return;
  updateConversation(conversation.id, (current) => ({
    ...current,
    provider: provider.id,
    model: resolveModel(provider, current.model),
  }));
}

/** 更新当前会话使用的模型；只接受该供应商模型列表里的名字。 */
// 只接受当前供应商声明过的模型名，防止手改 DOM 或旧数据带入无效值。
// 模型选择不改变供应商；两者不一致时以当前选择器里的值为准。
export function setConversationModel(model: string): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  const provider = resolveProvider(getAiInfo(), conversation.provider);
  if (provider === null || !provider.models.includes(model)) return;
  updateConversation(conversation.id, (current) => ({
    ...current,
    provider: provider.id,
    model,
  }));
}

/** 新建会话并切换过去；不同会话的 run 各自独立，互不影响。 */
// 新会话继承当前会话的供应商与模型，减少重复选择；
// 当前没有会话时传 null，由 resolve 逻辑回落到默认值。
// 新建是纯本地动作：不发命令，也不预分配 session_id；
// 真正的服务端会话等第一条指令发出后由返回快照带回。
export function startNewAiConversation(): void {
  const current = activeConversation();
  const provider = resolveProvider(getAiInfo(), current?.provider ?? null);
  const model = resolveModel(provider, current?.model ?? null);
  const conversation = createConversation(provider?.id ?? null, model);
  // 先切到新会话再裁剪：裁剪必须保住正在使用的会话，即使它最新也会入选。
  setConversations([...getConversations(), conversation]);
  setActiveId(conversation.id);
  setConversations(trimForLimit(getConversations(), conversation.id, AI_CHAT_CONVERSATION_LIMIT));
  commit();
}

/** 切换到历史会话；离开的会话继续保留草稿、历史与进行中的 run。 */
// 切换只改 activeId，不触碰目标会话的数据：
// 它可能还有进行中的 run，状态必须原样保留。
// 目标 id 不存在时静默返回，列表可能刚被别处删掉，界面不必弹错。
export function switchAiConversation(conversationId: string): void {
  if (!getConversations().some((conversation) => conversation.id === conversationId)) return;
  if (getActiveId() === conversationId) return;
  setActiveId(conversationId);
  commit();
}

/** 删除历史会话；执行中的会话不允许删除，避免 run 被藏在后台。 */
// 删除是本地操作，不取消服务端 run；因此执行中的会话直接拒绝删除，
// 否则 run 会失去界面入口，用户再也看不到它的结果。
// 返回 false 表示未删除，调用方据此提示而不是假装成功。
// 返回 false 只表示「没有删除」，调用方据此提示，不会出现半删除状态。
export function deleteAiConversation(conversationId: string): boolean {
  const target = findConversation(conversationId);
  // 忙碌判定包含发送、执行与停止中三种状态。
  if (target === null || conversationBusy(target)) return false;

  // 先摘除目标会话，再清理它专属的「恢复中」标记，
  // 避免按 id 索引的集合泄漏。
  setConversations(getConversations().filter((conversation) => conversation.id !== conversationId));
  resumingIds.delete(conversationId);
  if (getConversations().length === 0) {
    // 全部删空时补一个新会话，界面永远有一个可输入目标。
    const replacement = createConversation(null, null);
    setConversations([replacement]);
    setActiveId(replacement.id);
  } else if (getActiveId() === conversationId) {
    const next = [...getConversations()].sort((left, right) => right.createdAtMs - left.createdAtMs)[0];
    setActiveId(next?.id ?? getConversations()[0].id);
  }
  commit();
  // 走到这里说明删除成功且状态已提交。
  return true;
}

/** 重命名会话；空标题会被忽略，避免列表出现无法点击的空白项。 */
// 标题统一走 titleFromInstruction 归一化：去空白、截断长度、过滤空串。
// 归一化后仍是默认标题说明输入无效，直接返回 false，不改动原标题。
// 标题无效与 id 不存在都归为未修改，统一返回 false。
export function renameAiConversation(conversationId: string, title: string): boolean {
  const normalized = titleFromInstruction(title);
  if (normalized === DEFAULT_CONVERSATION_TITLE) return false;
  return updateConversation(conversationId, (conversation) => ({
    ...conversation,
    title: normalized,
  }));
}
