//! AI 对话的模块级状态仓库。
//!
//! 为什么不能继续把状态放在 AiChat 组件里：
//! 1. React Router 切页会卸载组件，聊天记录、草稿和进行中的 run 全部丢失；
//! 2. 卸载后轮询 effect 也被清理，切走期间危险动作确认会一直等到超时。
//!
//! 因此状态、轮询和 localStorage 持久化都放在模块作用域；组件只通过
//! `useSyncExternalStore` 订阅快照。关闭程序后从 localStorage 恢复会话列表，
//! 每个会话各自保留 teamserver session_id、草稿、模型选择与未完成 run。
import {
  EMPTY_RUN_STATE,
  POLL_INTERVAL_MS,
  applySnapshot,
  cancelAiRun,
  getAiRun,
  getAiStatus,
  isRunGoneError,
  isTerminal,
  normalizeServerSessionId,
  resolveModel,
  resolveProvider,
  resumeAiRun,
  startAiRun,
} from "./aiRun.ts";
import {
  AI_CHAT_CONVERSATION_LIMIT,
  AI_CHAT_STORAGE_KEY,
  AI_CHAT_TURN_LIMIT,
  parseAiChat,
  serializeAiChat,
  titleFromInstruction,
} from "./aiChatState.ts";
import type { AiConversation, ChatTurn, PersistedAiChat } from "./aiChatState.ts";
import type { AiStatus, ChatRunState, RunSnapshot, RunStatus } from "./aiRunTypes.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";

/** 服务端查不到 run 时的提示；用于把重启后残留的“执行中”会话收敛为失败。 */
const RUN_LOST_MESSAGE =
  "这条执行记录在 teamserver 上已不存在（可能服务端重启过或版本过旧），请重新发送";

/** 会话列表里展示的摘要；不把完整历史复制给侧栏，避免无谓重渲染。 */
export interface AiConversationSummary {
  /** 本地会话 id。 */
  id: string;
  /** 自动生成的标题。 */
  title: string;
  /** 会话选择的供应商 ID；null 表示跟随服务端默认值。 */
  provider: string | null;
  /** 会话选择的模型；null 表示跟随供应商默认值。 */
  model: string | null;
  /** 最近消息时间（Unix 毫秒）。 */
  updatedAtMs: number;
  /** 最近一轮状态；没有消息时为 null。 */
  status: RunStatus | null;
  /** 是否有 run 正在执行。 */
  running: boolean;
  /** 是否有危险动作等待确认。 */
  waitingConfirm: boolean;
  /** 启动请求是否仍在路上；此时还没有 run id。 */
  sending: boolean;
}

/** 组件订阅的完整界面快照；对象只在状态变化时整体替换。 */
export interface AiChatSnapshot {
  /** 所有会话摘要，按创建时间从新到旧排列。 */
  conversations: AiConversationSummary[];
  /** 当前选中的会话 id。 */
  activeId: string;
  /** 当前会话在 teamserver 侧的 session_id；蒸馏接口用它定位历史。 */
  sessionId: string;
  /** 当前会话标题。 */
  title: string;
  /** 当前会话的历史与对话轮次。 */
  turns: ChatTurn[];
  /** 当前会话的输入框草稿。 */
  input: string;
  /** 当前会话的启动请求进行中。 */
  sending: boolean;
  /** 当前会话的停止请求进行中。 */
  stopping: boolean;
  /** 当前会话的挂起恢复请求进行中。 */
  resuming: boolean;
  /** 当前会话选择的供应商 ID；null 表示使用服务端默认值。 */
  provider: string | null;
  /** 当前会话选择的模型；null 表示使用供应商默认值。 */
  model: string | null;
  /** teamserver AI 可用性与供应商目录；null 表示尚未读到。 */
  aiInfo: AiStatus | null;
  /** 读取 AI 状态失败的原因。 */
  statusError: string | null;
  /** 是否正在读取 AI 状态。 */
  statusLoading: boolean;
  /** 当前会话里被用户临时关闭的确认令牌；只存内存，刷新后重新弹出。 */
  dismissedToken: string | null;
}

/** 订阅回调；返回值用于取消订阅。 */
export type AiChatUnsubscribe = () => void;

/** localStorage 配额不足时依次尝试的会话数上限。 */
const PERSIST_CONVERSATION_FALLBACKS: readonly number[] = [AI_CHAT_CONVERSATION_LIMIT, 10, 5, 2, 1];

/** localStorage 配额不足时依次尝试的单会话轮次上限。 */
const PERSIST_TURN_FALLBACKS: readonly number[] = [AI_CHAT_TURN_LIMIT, 20, 10, 5, 1, 0];

/** 生成会话或本地轮次 id；非安全上下文没有 randomUUID 时退回时间戳加随机数。 */
function newLocalId(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `${prefix}-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

/** 新建一个空会话；每个会话都有独立的 teamserver 上下文。 */
function createConversation(provider: string | null, model: string | null): AiConversation {
  const now = Date.now();
  return {
    id: newLocalId("conversation"),
    sessionId: newLocalId("session"),
    title: "新会话",
    input: "",
    turns: [],
    provider,
    model,
    createdAtMs: now,
    updatedAtMs: now,
  };
}

/** 新建一轮空白状态；tools 单独给数组，避免多个 turn 共享同一引用。 */
function emptyState(): ChatRunState {
  return { ...EMPTY_RUN_STATE, tools: [] };
}

/** 把任意异常还原成可读中文。 */
function describeError(caught: unknown): string {
  const detail = parseHttpError(caught);
  const statusHint = httpStatusMessage(detail.status);
  if (statusHint) return `${statusHint}（${detail.message}）`;
  if (detail.code) return `${detail.code}：${detail.message}`;
  return detail.message || "请求失败，请重试";
}

/** 从 localStorage 读取上次关闭程序时的会话；不可用时返回 null。 */
function loadPersisted(): PersistedAiChat | null {
  if (typeof window === "undefined") return null;
  try {
    return parseAiChat(window.localStorage.getItem(AI_CHAT_STORAGE_KEY));
  } catch {
    // 隐私模式或存储被禁用时按首次打开处理，不影响本次使用。
    return null;
  }
}

/** 所有已挂载组件的订阅者；模块级轮询不依赖其中任何一个。 */
const listeners = new Set<() => void>();

/** 模块级轮询定时器；切页不清理，只有所有会话都到终态才停。 */
let pollTimer: ReturnType<typeof setInterval> | null = null;
/** 已经在途的 run id；同一 run 不重复发请求。 */
const pollingIds = new Set<string>();
/** 正在启动（还没有 run id）的会话 id。 */
const sendingIds = new Set<string>();
/** 正在停止 run 的会话 id。 */
const stoppingIds = new Set<string>();
/** 正在恢复挂起 run 的会话 id；恢复会新建 run，必须防重入。 */
const resumingIds = new Set<string>();
/** 每个会话被用户关掉的确认令牌；只存内存。 */
const dismissedTokens = new Map<string, string | null>();
/** 是否已经由页面触发过初始化；未触发前不联网。 */
let started = false;
/** 状态刷新防重入标记。 */
let statusGuard = false;
/** AI 状态与供应商目录；运行时字段，不进入 localStorage。 */
let aiInfo: AiStatus | null = null;
/** 最近一次状态读取失败原因。 */
let statusError: string | null = null;
/** 状态读取是否在途。 */
let statusLoading = true;

/** 恢复历史；没有数据时创建一个空会话，保证界面总有一个可输入目标。 */
const restored = loadPersisted();
let conversations: AiConversation[] =
  restored !== null && restored.conversations.length > 0
    ? restored.conversations.map((conversation) => ({
        ...conversation,
        sessionId:
          normalizeServerSessionId(conversation.sessionId) ?? newLocalId("session"),
      }))
    : [createConversation(null, null)];
let activeId =
  restored !== null && conversations.some((conversation) => conversation.id === restored.activeId)
    ? restored.activeId
    : (conversations[conversations.length - 1]?.id ?? "");

/** 找到指定会话；已删除的会话返回 null。 */
function findConversation(id: string): AiConversation | null {
  return conversations.find((conversation) => conversation.id === id) ?? null;
}

/** 当前会话；正常情况下永远存在。 */
function activeConversation(): AiConversation | null {
  return findConversation(activeId) ?? conversations[0] ?? null;
}

/** 找到会话里仍在执行的轮次；每个会话最多一个。 */
function activeTurnOf(conversation: AiConversation): ChatTurn | null {
  return (
    conversation.turns.find(
      (turn) => turn.runId !== null && !isTerminal(turn.state.status),
    ) ?? null
  );
}

/** 会话是否有 run 在跑，或启动请求还没拿到 run id。 */
function conversationBusy(conversation: AiConversation): boolean {
  return sendingIds.has(conversation.id) || activeTurnOf(conversation) !== null;
}

/**
 * 是否需要继续轮询。
 *
 * `suspended` 的 run 在服务端没有后台任务，状态只会在操作员手动恢复后变化；
 * 继续每 700ms 请求一次纯属浪费，界面改由「恢复执行」按钮驱动。
 */
function needsPolling(turn: ChatTurn): boolean {
  return (
    turn.runId !== null &&
    turn.state.status !== "suspended" &&
    !isTerminal(turn.state.status)
  );
}

/** 收集所有需要轮询的 run；跨会话并发执行，切走也不会停。 */
function allActiveTurns(): Array<{ conversation: AiConversation; turn: ChatTurn }> {
  const jobs: Array<{ conversation: AiConversation; turn: ChatTurn }> = [];
  for (const conversation of conversations) {
    for (const turn of conversation.turns) {
      if (needsPolling(turn)) {
        jobs.push({ conversation, turn });
      }
    }
  }
  return jobs;
}

/** 生成渲染用快照；列表倒序，让最近创建的会话在最上面。 */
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

/** 初次构建快照；`state` 尚未赋值时由 buildSnapshot 的可选访问兜底。 */
let state: AiChatSnapshot = buildSnapshot();

/** 停止轮询定时器。 */
function stopPolling(): void {
  if (pollTimer === null) return;
  if (typeof window !== "undefined") window.clearInterval(pollTimer);
  pollTimer = null;
}

/** 按当前是否有执行中的 run 启动或停止轮询；与组件生命周期完全解耦。 */
function syncPolling(): void {
  if (!started) return;
  if (allActiveTurns().length === 0) {
    stopPolling();
    return;
  }
  if (pollTimer !== null) return;

  pollTimer = window.setInterval(() => {
    void pollAllRuns();
  }, POLL_INTERVAL_MS);
  // 恢复历史时不必等 700ms，立刻向服务端校准一次状态。
  void pollAllRuns();
}

/** 用新快照替换状态，通知订阅者，并维护后台轮询。 */
function commit(): void {
  state = buildSnapshot();
  persistNow();
  for (const listener of [...listeners]) listener();
  syncPolling();
}

/** 按上限裁剪会话；正在使用的会话必须保留，即使它创建得最早。 */
function trimConversations(max: number): AiConversation[] {
  if (conversations.length <= max) return conversations;
  const sorted = [...conversations].sort((left, right) => left.createdAtMs - right.createdAtMs);
  const active = sorted.find((conversation) => conversation.id === activeId);
  if (active === undefined) return sorted.slice(-max);
  const others = sorted.filter((conversation) => conversation.id !== active.id);
  return [active, ...others.slice(Math.max(0, others.length - (max - 1)))];
}

/** 写入 localStorage；配额不足时逐步丢弃旧会话/旧轮次，保证近期数据能落盘。 */
function persistNow(): void {
  if (typeof window === "undefined") return;

  for (const conversationLimit of PERSIST_CONVERSATION_FALLBACKS) {
    const keptConversations = trimConversations(conversationLimit);
    for (const turnLimit of PERSIST_TURN_FALLBACKS) {
      try {
        const condensed = keptConversations.map((conversation) => ({
          ...conversation,
          turns: conversation.turns.slice(
            Math.max(0, conversation.turns.length - Math.min(turnLimit, AI_CHAT_TURN_LIMIT)),
          ),
        }));
        window.localStorage.setItem(AI_CHAT_STORAGE_KEY, serializeAiChat(activeId, condensed));
        return;
      } catch {
        // 配额不足时继续尝试更小的快照；全部失败就放弃本次落盘。
      }
    }
  }
}

/** 采用服务端返回的会话 ID；服务端可能新生成或规范化 ID。 */
function adoptServerSessionId(conversationId: string, serverSessionId: unknown): void {
  const next = normalizeServerSessionId(serverSessionId);
  if (next === null) return;
  const current = findConversation(conversationId);
  if (current === null || current.sessionId === next) return;
  updateConversation(conversationId, (conversation) => ({ ...conversation, sessionId: next }));
}

/** 替换指定会话；找不到时保持原状态，避免异步回包误建已删除会话。 */
function updateConversation(
  conversationId: string,
  update: (conversation: AiConversation) => AiConversation,
): boolean {
  let found = false;
  conversations = conversations.map((conversation) => {
    if (conversation.id !== conversationId) return conversation;
    found = true;
    return update(conversation);
  });
  if (!found) return false;
  commit();
  return true;
}

/** 替换指定轮次；时间戳可由服务端快照覆盖，便于列表显示最近活动。 */
function updateTurn(
  conversationId: string,
  turnId: string,
  update: (turn: ChatTurn) => ChatTurn,
  updatedAtMs?: number,
): void {
  updateConversation(conversationId, (conversation) => ({
    ...conversation,
    turns: conversation.turns.map((turn) => (turn.id === turnId ? update(turn) : turn)),
    updatedAtMs: updatedAtMs ?? Date.now(),
  }));
}

/** 拉取单个 run 的增量事件；失败只记传输错误，不丢已有数据。 */
async function pollRun(
  conversationId: string,
  turnId: string,
  runId: string,
  after: number,
): Promise<void> {
  if (pollingIds.has(runId)) return;
  pollingIds.add(runId);
  try {
    const snapshot = await getAiRun(runId, after);
    const conversation = findConversation(conversationId);
    const current = conversation?.turns.find((turn) => turn.id === turnId) ?? null;
    if (conversation === null || current === null || current.runId !== runId) return;
    // 本地已经到终态时，忽略迟到的旧轮询结果，避免状态倒退。
    if (isTerminal(current.state.status) && !isTerminal(snapshot.status)) return;

    adoptServerSessionId(conversationId, snapshot.session_id);
    const nextState = applySnapshot(current.state, snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({ ...turn, state: nextState, transportError: null }),
      snapshot.updated_at_ms,
    );
  } catch (caught) {
    const conversation = findConversation(conversationId);
    const stillCurrent =
      conversation?.turns.some((turn) => turn.id === turnId && turn.runId === runId) ?? false;
    if (!stillCurrent) return;
    // 服务端已经没有这个 run（teamserver 重启、run 过期或旧版服务端没有 AI 接口）。
    // 继续轮询只会让会话永远显示“执行中”，这里直接落成失败，并把原因写清楚。
    if (isRunGoneError(caught)) {
      updateTurn(conversationId, turnId, (turn) => ({
        ...turn,
        state: {
          ...turn.state,
          status: "failed",
          error: RUN_LOST_MESSAGE,
          pending: null,
        },
        transportError: null,
      }));
      return;
    }
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      transportError: describeError(caught),
    }));
  } finally {
    pollingIds.delete(runId);
    syncPolling();
  }
}

/** 扫描所有会话的活跃 run；不同会话并发，同一 run 由 pollingIds 防重入。 */
async function pollAllRuns(): Promise<void> {
  const jobs = allActiveTurns();
  if (jobs.length === 0) {
    stopPolling();
    return;
  }
  await Promise.all(
    jobs.map(({ conversation, turn }) => {
      if (turn.runId === null) return Promise.resolve();
      return pollRun(conversation.id, turn.id, turn.runId, turn.state.lastSeq);
    }),
  );
}

/** 读取 AI 可用性与供应商目录；失败时保留旧值，只记录错误。 */
export async function refreshAiStatus(): Promise<void> {
  if (statusGuard) return;
  statusGuard = true;
  statusLoading = true;
  commit();
  try {
    aiInfo = await getAiStatus();
    statusError = null;
  } catch (caught) {
    statusError = describeError(caught);
  } finally {
    statusGuard = false;
    statusLoading = false;
    commit();
  }
}

/** 首次挂载时初始化：读一次模型状态，并恢复上次未完成的 run。 */
export function ensureAiChatStarted(): void {
  if (started) return;
  started = true;
  void refreshAiStatus();
  syncPolling();
}

/** 更新当前会话的输入框草稿并立即持久化，切页或重启后仍在。 */
export function setAiChatInput(value: string): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  updateConversation(conversation.id, (current) => ({ ...current, input: value }));
}

/** 更新当前会话使用的供应商；模型自动回落到该供应商的默认值。 */
export function setConversationProvider(providerId: string): void {
  const conversation = activeConversation();
  const provider = state.aiInfo?.providers.find((item) => item.id === providerId) ?? null;
  if (conversation === null || provider === null) return;
  updateConversation(conversation.id, (current) => ({
    ...current,
    provider: provider.id,
    model: resolveModel(provider, current.model),
  }));
}

/** 更新当前会话使用的模型；只接受该供应商模型列表里的名字。 */
export function setConversationModel(model: string): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  const provider = resolveProvider(state.aiInfo, conversation.provider);
  if (provider === null || !provider.models.includes(model)) return;
  updateConversation(conversation.id, (current) => ({
    ...current,
    provider: provider.id,
    model,
  }));
}

/** 发送一条指令：先插入占位气泡，再换成服务端快照。 */
export async function sendAiInstruction(): Promise<void> {
  const conversation = activeConversation();
  if (conversation === null) return;

  const instruction = conversation.input.trim();
  if (!instruction || sendingIds.has(conversation.id)) return;
  if (activeTurnOf(conversation) !== null) return;

  const provider = resolveProvider(state.aiInfo, conversation.provider);
  const model = resolveModel(provider, conversation.model);
  if (provider === null || model === null || !provider.available) return;

  const conversationId = conversation.id;
  const sessionId = conversation.sessionId;
  const turnId = newLocalId("turn");
  const now = Date.now();
  const placeholder: ChatTurn = {
    id: turnId,
    runId: null,
    instruction,
    startedAtMs: now,
    state: emptyState(),
    transportError: null,
  };
  sendingIds.add(conversationId);
  conversations = conversations.map((current) =>
    current.id === conversationId
      ? {
          ...current,
          title:
            current.turns.length === 0 || current.title === "新会话"
              ? titleFromInstruction(instruction)
              : current.title,
          input: "",
          provider: provider.id,
          model,
          turns: [...current.turns, placeholder],
          updatedAtMs: now,
        }
      : current,
  );
  commit();

  try {
    const snapshot = await startAiRun(instruction, sessionId, provider.id, model);
    // 服务端可能生成或规范化 session_id；后续轮次必须沿用同一个 ID。
    adoptServerSessionId(conversationId, snapshot.session_id);
    const initialState = applySnapshot(emptyState(), snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({
        ...turn,
        runId: snapshot.run_id,
        state: initialState,
        transportError: null,
      }),
      snapshot.updated_at_ms,
    );
  } catch (caught) {
    const message = describeError(caught);
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      state: { ...turn.state, status: "failed", error: message },
      transportError: message,
    }));
  } finally {
    sendingIds.delete(conversationId);
    commit();
  }
}

/** 停止当前会话的 run；取消结果同样以服务端快照为准。 */
export async function stopActiveAiRun(): Promise<void> {
  const conversation = activeConversation();
  if (conversation === null || stoppingIds.has(conversation.id)) return;
  const current = activeTurnOf(conversation);
  if (current === null || current.runId === null) return;

  const conversationId = conversation.id;
  const turnId = current.id;
  const runId = current.runId;
  stoppingIds.add(conversationId);
  commit();
  try {
    const snapshot = await cancelAiRun(runId);
    const target = findConversation(conversationId)?.turns.find((turn) => turn.id === turnId);
    if (target === undefined) return;
    const nextState = applySnapshot(target.state, snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({ ...turn, state: nextState, transportError: null }),
      snapshot.updated_at_ms,
    );
  } catch (caught) {
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      transportError: describeError(caught),
    }));
  } finally {
    stoppingIds.delete(conversationId);
    commit();
  }
}

/**
 * 恢复当前会话里第一条挂起的 run。
 *
 * 服务端恢复不是续跑旧 run，而是沿用 session_id / 指令 / 供应商新建一次 run，
 * 因此必须把轮次的 run_id 换成新值，否则后续轮询打到旧 run 会一直 404。
 * 旧 run 里没有回填结果的工具调用不会被重放，是否重试由 AI 在新 run 里自行决定。
 */
export async function resumeSuspendedAiRun(): Promise<void> {
  const conversation = activeConversation();
  if (conversation === null || resumingIds.has(conversation.id)) return;
  const suspended = conversation.turns.find(
    (turn) => turn.runId !== null && turn.state.status === "suspended",
  );
  if (suspended === undefined || suspended.runId === null) return;

  const conversationId = conversation.id;
  const turnId = suspended.id;
  const runId = suspended.runId;
  resumingIds.add(conversationId);
  commit();
  try {
    const snapshot = await resumeAiRun(runId);
    adoptServerSessionId(conversationId, snapshot.session_id);
    const target = findConversation(conversationId)?.turns.find((turn) => turn.id === turnId);
    if (target === undefined) return;
    const nextState = applySnapshot(target.state, snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({ ...turn, runId: snapshot.run_id, state: nextState, transportError: null }),
      snapshot.updated_at_ms,
    );
  } catch (caught) {
    // 恢复失败不改状态，保留「已挂起」，操作员可以再点一次。
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      transportError: describeError(caught),
    }));
  } finally {
    resumingIds.delete(conversationId);
    commit();
  }
}

/** 清掉一条轮次的事件窗口过期提示；只影响界面，不改 run 状态。 */
export function clearResyncNotice(conversationId: string, turnId: string): void {
  const target = findConversation(conversationId)?.turns.find((turn) => turn.id === turnId);
  if (target === undefined || target.state.resyncNotice === null) return;
  updateTurn(conversationId, turnId, (turn) => ({
    ...turn,
    state: { ...turn.state, resyncNotice: null },
  }));
}

/** 确认成功后用服务端快照接管，继续由后台轮询推进。 */
export function confirmAiRunSnapshot(snapshot: RunSnapshot): void {
  for (const conversation of conversations) {
    const current = conversation.turns.find((turn) => turn.runId === snapshot.run_id);
    if (current === undefined) continue;
    const nextState = applySnapshot(current.state, snapshot);
    dismissedTokens.delete(conversation.id);
    updateTurn(
      conversation.id,
      current.id,
      (turn) => ({ ...turn, state: nextState, transportError: null }),
      snapshot.updated_at_ms,
    );
    return;
  }
}

/** 关闭或重新打开当前会话的待确认弹窗；令牌只留内存，不进入 localStorage。 */
export function dismissAiPending(token: string | null): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  dismissedTokens.set(conversation.id, token);
  commit();
}

/** 新建会话并切换过去；不同会话的 run 可以并行，不会丢后台轮询。 */
export function startNewAiConversation(): void {
  const current = activeConversation();
  const provider = resolveProvider(state.aiInfo, current?.provider ?? null);
  const model = resolveModel(provider, current?.model ?? null);
  const conversation = createConversation(provider?.id ?? null, model);
  conversations = [...conversations, conversation];
  activeId = conversation.id;
  conversations = trimConversations(AI_CHAT_CONVERSATION_LIMIT);
  commit();
}

/** 切换到历史会话；离开的会话继续保留草稿、历史与后台轮询。 */
export function switchAiConversation(conversationId: string): void {
  if (!conversations.some((conversation) => conversation.id === conversationId)) return;
  if (activeId === conversationId) return;
  activeId = conversationId;
  commit();
}

/** 删除历史会话；执行中的会话不允许删除，避免 run 被藏在后台。 */
export function deleteAiConversation(conversationId: string): boolean {
  const target = findConversation(conversationId);
  if (target === null || conversationBusy(target)) return false;

  conversations = conversations.filter((conversation) => conversation.id !== conversationId);
  dismissedTokens.delete(conversationId);
  resumingIds.delete(conversationId);
  if (conversations.length === 0) {
    const replacement = createConversation(null, null);
    conversations = [replacement];
    activeId = replacement.id;
  } else if (activeId === conversationId) {
    activeId = [...conversations].sort(
      (left, right) => right.createdAtMs - left.createdAtMs,
    )[0]?.id ?? conversations[0].id;
  }
  commit();
  return true;
}

/** 重命名会话；空标题会被忽略，避免列表出现无法点击的空白项。 */
export function renameAiConversation(conversationId: string, title: string): boolean {
  const normalized = titleFromInstruction(title);
  if (normalized === "新会话") return false;
  return updateConversation(conversationId, (conversation) => ({
    ...conversation,
    title: normalized,
  }));
}

/** 读取当前快照；同一状态期间返回同一引用，满足 useSyncExternalStore 的约定。 */
export function getAiChatSnapshot(): AiChatSnapshot {
  return state;
}

/** 订阅状态变化；组件卸载只取消界面订阅，不影响后台轮询。 */
export function subscribeAiChat(listener: () => void): AiChatUnsubscribe {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}