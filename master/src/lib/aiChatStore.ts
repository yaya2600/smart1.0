//! AI 对话的模块级状态仓库。
//!
//! 为什么不能继续把状态放在 AiChat 组件里：
//! 1. React Router 切页会卸载组件，聊天记录、草稿和进行中的 run 全部丢失；
//! 2. 卸载后轮询 effect 也被清理，切走期间危险动作确认会一直等到超时。
//!
//! 因此状态、轮询和 localStorage 持久化都放在模块作用域；组件只通过
//! `useSyncExternalStore` 订阅快照。关闭程序后从 localStorage 恢复历史，
//! 未完成的 run 会根据 run id 继续轮询服务端，直到拿到终态。
import { POLL_INTERVAL_MS, EMPTY_RUN_STATE, applySnapshot, cancelAiRun, getAiRun, getAiStatus, isTerminal, startAiRun } from "./aiRun.ts";
import {
  AI_CHAT_STORAGE_KEY,
  AI_CHAT_TURN_LIMIT,
  parseAiChat,
  serializeAiChat,
} from "./aiChatState.ts";
import type { ChatTurn, PersistedAiChat } from "./aiChatState.ts";
import type { AiStatus, ChatRunState, RunSnapshot } from "./aiRunTypes.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";

/** 组件订阅的完整界面快照；对象只在状态变化时整体替换。 */
export interface AiChatSnapshot {
  /** 历史与当前对话轮次。 */
  turns: ChatTurn[];
  /** 输入框草稿。 */
  input: string;
  /** 启动请求进行中。 */
  sending: boolean;
  /** 停止请求进行中。 */
  stopping: boolean;
  /** teamserver AI 可用性；null 表示尚未读到。 */
  aiInfo: AiStatus | null;
  /** 读取 AI 状态失败的原因。 */
  statusError: string | null;
  /** 是否正在读取 AI 状态。 */
  statusLoading: boolean;
  /** 被用户临时关闭的确认令牌；只存内存，刷新后重新弹出。 */
  dismissedToken: string | null;
}

/** 订阅回调；返回值用于取消订阅。 */
export type AiChatUnsubscribe = () => void;

/** localStorage 写入失败时最多倒退尝试的轮数（只影响落盘，不影响内存数据）。 */
const PERSIST_FALLBACK_TURNS = 10;

/** 生成会话或本地轮次 id；非安全上下文没有 randomUUID 时退回时间戳加随机数。 */
function newSessionId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `session-${Date.now()}-${Math.random().toString(16).slice(2)}`;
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

/** 从 localStorage 读取上次关闭程序时的对话；不可用时返回 null。 */
function loadPersisted(): PersistedAiChat | null {
  if (typeof window === "undefined") return null;
  try {
    return parseAiChat(window.localStorage.getItem(AI_CHAT_STORAGE_KEY));
  } catch {
    // 隐私模式或存储被禁用时按首次打开处理，不影响本次使用。
    return null;
  }
}

/** 启动时恢复一次；没有历史数据时创建新会话 id。 */
const restored = loadPersisted();
let sessionId = restored?.sessionId || newSessionId();
let state: AiChatSnapshot = {
  turns: restored?.turns ?? [],
  input: restored?.input ?? "",
  sending: false,
  stopping: false,
  aiInfo: null,
  statusError: null,
  statusLoading: true,
  dismissedToken: null,
};

/** 所有已挂载组件的订阅者；模块级轮询不依赖其中任何一个。 */
const listeners = new Set<() => void>();

/** 模块级轮询定时器；切页不清理，只有所有 run 都到终态才停。 */
let pollTimer: ReturnType<typeof setInterval> | null = null;
/** 轮询请求是否在途，避免慢请求叠加。 */
let pollInFlight = false;
/** 是否已经由页面触发过初始化；未触发前不联网。 */
let started = false;
/** 发送与停止的防重入标记。 */
let sendGuard = false;
let stopGuard = false;
/** 状态刷新防重入标记。 */
let statusGuard = false;

/** 写入 localStorage；配额不足时逐步丢弃最旧轮次，保证至少能留下近期对话。 */
function persistNow(): void {
  if (typeof window === "undefined") return;

  const turnCount = state.turns.length;
  const candidates = new Set<number>([
    Math.min(turnCount, AI_CHAT_TURN_LIMIT),
    Math.min(turnCount, PERSIST_FALLBACK_TURNS),
    Math.min(turnCount, 1),
    0,
  ]);

  for (const keep of candidates) {
    try {
      const keptTurns = state.turns.slice(Math.max(0, turnCount - keep));
      const raw = serializeAiChat(sessionId, state.input, keptTurns);
      window.localStorage.setItem(AI_CHAT_STORAGE_KEY, raw);
      return;
    } catch {
      // 配额不足时继续尝试更小的快照；全部失败就放弃本次落盘。
    }
  }
}

/** 找到当前仍在执行的轮次；同一时间只允许一轮，避免模型上下文交叉。 */
function activeTurn(): ChatTurn | null {
  return state.turns.find((turn) => turn.runId !== null && !isTerminal(turn.state.status)) ?? null;
}

/** 停止轮询定时器。 */
function stopPolling(): void {
  if (pollTimer === null) return;
  window.clearInterval(pollTimer);
  pollTimer = null;
}

/** 按当前是否有执行中的 run 启动或停止轮询；与组件生命周期完全解耦。 */
function syncPolling(): void {
  if (!started) return;
  if (activeTurn() === null) {
    stopPolling();
    return;
  }
  if (pollTimer !== null) return;

  pollTimer = window.setInterval(() => {
    void pollActiveRun();
  }, POLL_INTERVAL_MS);
  // 恢复历史时不必等 700ms，立刻向服务端校准一次状态。
  void pollActiveRun();
}

/** 用新快照替换状态，通知订阅者，并维护后台轮询。 */
function commit(next: AiChatSnapshot): void {
  state = next;
  persistNow();
  for (const listener of [...listeners]) listener();
  syncPolling();
}

/** 替换指定轮次；找不到时保持原状态，避免恢复期间误建记录。 */
function updateTurn(turnId: string, update: (turn: ChatTurn) => ChatTurn): void {
  let found = false;
  const turns = state.turns.map((turn) => {
    if (turn.id !== turnId) return turn;
    found = true;
    return update(turn);
  });
  if (!found) return;
  commit({ ...state, turns });
}

/** 拉取当前 run 的增量事件并更新界面；失败只记传输错误，不丢已有数据。 */
async function pollActiveRun(): Promise<void> {
  if (pollInFlight) return;

  const running = activeTurn();
  if (running === null || running.runId === null) {
    stopPolling();
    return;
  }

  const turnId = running.id;
  const runId = running.runId;
  const after = running.state.lastSeq;
  pollInFlight = true;
  try {
    const snapshot = await getAiRun(runId, after);
    const current = state.turns.find((turn) => turn.id === turnId);
    if (current === undefined || current.runId !== runId) return;
    // 本地已经到终态时，忽略迟到的旧轮询结果，避免状态倒退。
    if (isTerminal(current.state.status) && !isTerminal(snapshot.status)) return;

    const nextState = applySnapshot(current.state, snapshot);
    updateTurn(turnId, (turn) => ({
      ...turn,
      state: nextState,
      transportError: null,
    }));
  } catch (caught) {
    const current = state.turns.find((turn) => turn.id === turnId);
    if (current !== undefined) {
      updateTurn(turnId, (turn) => ({
        ...turn,
        transportError: describeError(caught),
      }));
    }
  } finally {
    pollInFlight = false;
    syncPolling();
  }
}

/** 读取 AI 可用性；失败时保留旧值，只记录错误。 */
export async function refreshAiStatus(): Promise<void> {
  if (statusGuard) return;
  statusGuard = true;
  commit({ ...state, statusLoading: true });
  try {
    const info = await getAiStatus();
    commit({ ...state, aiInfo: info, statusError: null, statusLoading: false });
  } catch (caught) {
    commit({ ...state, statusError: describeError(caught), statusLoading: false });
  } finally {
    statusGuard = false;
  }
}

/** 首次挂载时初始化：读一次模型状态，并恢复上次未完成的 run。 */
export function ensureAiChatStarted(): void {
  if (started) return;
  started = true;
  void refreshAiStatus();
  syncPolling();
}

/** 更新输入框草稿并立即持久化，切页或重启后仍在。 */
export function setAiChatInput(value: string): void {
  commit({ ...state, input: value });
}

/** 发送一条指令：先插入占位气泡，再换成服务端快照。 */
export async function sendAiInstruction(): Promise<void> {
  const instruction = state.input.trim();
  if (!instruction || sendGuard) return;
  if (activeTurn() !== null) return;

  sendGuard = true;
  const turnId = newSessionId();
  const placeholder: ChatTurn = {
    id: turnId,
    runId: null,
    instruction,
    startedAtMs: Date.now(),
    state: emptyState(),
    transportError: null,
  };
  commit({
    ...state,
    turns: [...state.turns, placeholder],
    input: "",
    sending: true,
  });

  try {
    const snapshot = await startAiRun(instruction, sessionId);
    const initialState = applySnapshot(emptyState(), snapshot);
    updateTurn(turnId, (turn) => ({
      ...turn,
      runId: snapshot.run_id,
      state: initialState,
      transportError: null,
    }));
  } catch (caught) {
    const message = describeError(caught);
    updateTurn(turnId, (turn) => ({
      ...turn,
      state: { ...turn.state, status: "failed", error: message },
      transportError: message,
    }));
  } finally {
    sendGuard = false;
    commit({ ...state, sending: false });
  }
}

/** 停止当前 run；取消结果同样以服务端快照为准。 */
export async function stopActiveAiRun(): Promise<void> {
  if (stopGuard) return;
  const current = activeTurn();
  if (current === null || current.runId === null) return;

  const turnId = current.id;
  const runId = current.runId;
  stopGuard = true;
  commit({ ...state, stopping: true });
  try {
    const snapshot = await cancelAiRun(runId);
    const target = state.turns.find((turn) => turn.id === turnId);
    if (target === undefined) return;
    const nextState = applySnapshot(target.state, snapshot);
    updateTurn(turnId, (turn) => ({
      ...turn,
      state: nextState,
      transportError: null,
    }));
  } catch (caught) {
    updateTurn(turnId, (turn) => ({
      ...turn,
      transportError: describeError(caught),
    }));
  } finally {
    stopGuard = false;
    commit({ ...state, stopping: false });
  }
}

/** 确认成功后用服务端快照接管，继续由后台轮询推进。 */
export function confirmAiRunSnapshot(snapshot: RunSnapshot): void {
  const current = state.turns.find((turn) => turn.runId === snapshot.run_id);
  if (current === undefined) return;
  const nextState = applySnapshot(current.state, snapshot);
  const turns = state.turns.map((turn) =>
    turn.id === current.id
      ? { ...turn, state: nextState, transportError: null }
      : turn,
  );
  commit({ ...state, turns, dismissedToken: null });
}

/** 关闭或重新打开某个待确认弹窗；令牌只留内存，不进入 localStorage。 */
export function dismissAiPending(token: string | null): void {
  commit({ ...state, dismissedToken: token });
}

/** 开新会话：只在没有执行中的 run 时允许，避免旧 run 被丢在后台。 */
export function startNewAiConversation(): void {
  if (activeTurn() !== null || state.sending) return;

  sessionId = newSessionId();
  commit({
    ...state,
    turns: [],
    input: "",
    dismissedToken: null,
    sending: false,
    stopping: false,
  });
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