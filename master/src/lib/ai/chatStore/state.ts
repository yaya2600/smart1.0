//! AI 对话仓库的模块级状态：会话列表、订阅者、快照构建与提交通道。
//!
//! 状态放在模块作用域而不是组件里：切页会卸载组件，聊天记录、草稿和进行中
//! 的 run 都不能丢。组件通过 `useSyncExternalStore` 订阅本模块快照。
//! 这里不持有任何定时器：run 推进完全由 `ai:token` / `agent:event` 事件驱动。

import type { AiStatus } from "../../aiRunTypes.ts";
import type { AiConversation, ChatTurn } from "../chatState/types.ts";
import { isLiveStatus } from "../runEvents.ts";
import { normalizeServerSessionId } from "../runNormalize.ts";
import { createConversation, newLocalId } from "./model.ts";
import { persistChat, readPersisted } from "./persist.ts";
import type { AiChatSnapshot, AiChatUnsubscribe, AiConversationSummary } from "./types.ts";

/** 已在途的启动会话 id；用于按钮防重入。 */
export const sendingIds = new Set<string>();
/** 正在请求取消的会话 id。 */
export const stoppingIds = new Set<string>();
/** 正在请求恢复挂起 run 的会话 id。 */
export const resumingIds = new Set<string>();
/** 每个会话被用户关掉的确认令牌；只存内存。 */
export const dismissedTokens = new Map<string, string | null>();

/** 所有已挂载组件的订阅者；与任何组件生命周期无关。 */
// 订阅者集合只增删函数引用，不参与快照构建；
// 这样组件卸载不会影响任何业务状态。
const listeners = new Set<() => void>();

/** 是否已经由页面触发过初始化；未触发前不订阅事件、不读状态。 */
// 初始化标记与 React 渲染解耦：即使页面被快速卸载又挂载，
// 事件桥也只会建立一次。
let started = false;
/** Rust 侧 AI 状态与供应商目录；运行时字段，不进入 localStorage。 */
// 供应商目录属于运行期数据，重启后重新拉取，不写 localStorage。
let aiInfo: AiStatus | null = null;
/** 最近一次状态读取失败原因。 */
// 只保留最近一次错误，旧的错误没有保留价值。
let statusError: string | null = null;
/** 状态读取是否在途。 */
// 初始为 true：首次挂载时界面应先显示加载态，而不是「无供应商」。
let statusLoading = true;

/** 恢复历史；没有数据时创建一个空会话，保证界面总有一个可输入目标。 */
const restored = readPersisted();
// 恢复历史时逐条规范 sessionId：旧版本可能存了空串或非法值，
// 非法值会让 Rust 侧找不到上下文，必须在进入状态前修正。
let conversations: AiConversation[] =
  restored !== null && restored.conversations.length > 0
    ? restored.conversations.map((conversation) => ({
        ...conversation,
        // 旧数据里的 session_id 可能是空串或非法值，统一规范一次。
        sessionId: normalizeServerSessionId(conversation.sessionId) ?? newLocalId("session"),
      }))
    : [createConversation(null, null)];

/** 当前选中的会话 id；恢复时优先回到离开前的会话。 */
// 优先恢复上次离开的会话；该会话已被裁掉时退回列表最后一项。
// 两者都为空时返回空串，界面会自行创建一个新会话。
let activeId =
  restored !== null && conversations.some((conversation) => conversation.id === restored.activeId)
    ? restored.activeId
    : (conversations[conversations.length - 1]?.id ?? "");

/** 当前渲染快照；提交时整体替换，保证 useSyncExternalStore 的引用稳定。 */
let state: AiChatSnapshot;

/** 读取会话列表（可变引用，调用方不得原地修改）。 */
export function getConversations(): AiConversation[] {
  return conversations;
}

/** 整体替换会话列表；仅在仓库内部使用。 */
export function setConversations(next: AiConversation[]): void {
  conversations = next;
}

/** 读取当前会话 id。 */
export function getActiveId(): string {
  return activeId;
}

/** 切换当前会话 id；只在仓库内部使用。 */
export function setActiveId(next: string): void {
  activeId = next;
}

/** 读取 AI 状态；页面选择供应商时使用。 */
export function getAiInfo(): AiStatus | null {
  return aiInfo;
}

/** 写入 AI 状态。 */
export function setAiInfo(next: AiStatus | null): void {
  aiInfo = next;
}

/** 读取状态错误。 */
export function getStatusError(): string | null {
  return statusError;
}

/** 写入状态错误。 */
export function setStatusError(next: string | null): void {
  statusError = next;
}

/** 读取状态加载标记。 */
export function getStatusLoading(): boolean {
  return statusLoading;
}

/** 写入状态加载标记。 */
export function setStatusLoading(next: boolean): void {
  statusLoading = next;
}

/** 是否已经初始化过事件桥。 */
export function getStarted(): boolean {
  return started;
}

/** 标记已初始化；避免重复订阅。 */
export function markStarted(): void {
  started = true;
}

/** 找到指定会话；已删除的会话返回 null。 */
export function findConversation(id: string): AiConversation | null {
  return conversations.find((conversation) => conversation.id === id) ?? null;
}

/** 当前会话；正常情况下永远存在。 */
export function activeConversation(): AiConversation | null {
  return findConversation(activeId) ?? conversations[0] ?? null;
}

/**
 * 找到会话里仍占用运行时的轮次；每个会话最多一个。
 *
 * 口径用 `isLiveStatus` 而不是「非终态」：挂起（suspended）的旧轮次后端已经不在跑，
 * 不能因为它把发送按钮和删除入口永久锁死；等待确认仍然算活跃，必须先处置。
 */
export function activeTurnOf(conversation: AiConversation): ChatTurn | null {
  return conversation.turns.find((turn) => turn.runId !== null && isLiveStatus(turn.state.status)) ?? null;
}

/** 会话是否有 run 在跑，或启动请求还没拿到 run id。 */
export function conversationBusy(conversation: AiConversation): boolean {
  return sendingIds.has(conversation.id) || activeTurnOf(conversation) !== null;
}

/** 生成渲染用快照；列表倒序，让最近创建的会话在最上面。 */
// 快照是只读投影：每次提交重新构建，不在原对象上改字段，
// 保证 useSyncExternalStore 通过引用比较就能发现变化。
function buildSnapshot(): AiChatSnapshot {
  const active = activeConversation();
  const summaries = [...conversations]
    .sort((left, right) => right.createdAtMs - left.createdAtMs)
    .map((conversation) => {
      const runningTurn = activeTurnOf(conversation);
      const lastTurn = conversation.turns[conversation.turns.length - 1] ?? null;
      return {
        id: conversation.id,
        title: conversation.title,
        provider: conversation.provider,
        model: conversation.model,
        updatedAtMs: conversation.updatedAtMs,
        status: runningTurn?.state.status ?? lastTurn?.state.status ?? null,
        running: runningTurn !== null,
        waitingConfirm: conversation.turns.some((turn) => turn.state.pending !== null),
        sending: sendingIds.has(conversation.id),
      } satisfies AiConversationSummary;
    });

  return {
    conversations: summaries,
    activeId: active?.id ?? "",
    sessionId: active?.sessionId ?? "",
    title: active?.title ?? "新会话",
    turns: active?.turns ?? [],
    input: active?.input ?? "",
    sending: active !== null && sendingIds.has(active.id),
    stopping: active !== null && stoppingIds.has(active.id),
    resuming: active !== null && resumingIds.has(active.id),
    provider: active?.provider ?? null,
    model: active?.model ?? null,
    aiInfo,
    statusError,
    statusLoading,
    dismissedToken: active !== null ? (dismissedTokens.get(active.id) ?? null) : null,
  };
}

state = buildSnapshot();

/**
 * 用新快照替换状态并通知订阅者。
 *
 * `persist === false` 用于高频流式增量：只刷新界面，落盘留给状态跃迁或
 * 终态事件，避免每收到一个 token 就写一次 localStorage。
 */
// 先构建快照再落盘：即使 localStorage 抛异常，界面也已经拿到新状态。
// 通知订阅者前复制一份列表，避免回调里增删订阅导致遍历异常。
export function commit(persist: boolean = true): void {
  state = buildSnapshot();
  if (persist) persistChat(conversations, activeId);
  for (const listener of [...listeners]) listener();
}

/** 读取当前快照；同一状态期间返回同一引用，满足 useSyncExternalStore 的约定。 */
// 同一状态期间必须返回同一引用，否则 React 会判定为持续变化。
export function getAiChatSnapshot(): AiChatSnapshot {
  return state;
}

/** 订阅状态变化；组件卸载只取消界面订阅，不影响事件桥。 */
// 返回值即取消订阅函数，正好满足 useSyncExternalStore 的契约。
export function subscribeAiChat(listener: () => void): AiChatUnsubscribe {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
