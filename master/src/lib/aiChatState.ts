//! AI 对话的持久化数据结构与纯函数。
//!
//! 页面离开再回来不能丢数据，关闭程序再打开也要能恢复；因此这里把
//! localStorage 的读写和字段校验独立出来，组件只负责订阅 store。
//!
//! 安全约束：确认令牌（pending.token）只允许停在内存里。序列化时强制清空
//! pending，恢复后由 store 重新向 teamserver 拉取快照，令牌不会落盘。
import type { ChatRunState, RunStatus, ToolTrace } from "./aiRunTypes.ts";

/** localStorage 键名：与会话、脚本等其他本机数据保持 `smartlink.*` 前缀。 */
export const AI_CHAT_STORAGE_KEY = "smartlink.ai-chat.state";

/** 持久化格式版本；v2 起支持多个独立会话。 */
export const AI_CHAT_STORAGE_VERSION = 2;

/** 最多保留的会话数；超出后丢弃最旧的，防止 localStorage 无限增长。 */
export const AI_CHAT_CONVERSATION_LIMIT = 20;

/** 每个会话最多保留的对话轮数；超出后丢弃最旧的。 */
export const AI_CHAT_TURN_LIMIT = 40;

/** 自动生成会话标题时保留的字符数；只影响列表宽度，不截断消息正文。 */
export const AI_CHAT_TITLE_LIMIT = 18;

/** 上次关闭程序时还没拿到 run id 的占位轮次，恢复时要转成明确失败。 */
const STALE_START_MESSAGE = "上次关闭程序时这条指令还没有启动完成，请重新发送";

/** 可以安全落盘的状态集合；用于过滤被手改坏的 JSON。 */
const RUN_STATUSES: readonly RunStatus[] = [
  "queued",
  "running",
  "awaiting_approval",
  "waiting_confirm",
  "suspended",
  "completed",
  "done",
  "failed",
  "cancelled",
];

/** 已有终态的状态集合；用于判断占位轮次是否需要改成失败。 */
const TERMINAL_STATUSES: readonly RunStatus[] = ["completed", "done", "failed", "cancelled"];

/** 一轮对话在前端的完整状态：用户指令 + 服务端 run 快照。 */
export interface ChatTurn {
  /** 前端本地 id；轮询和确认都用它定位这一轮。 */
  id: string;
  /** 服务端 run id；启动失败或尚未返回时为 null。 */
  runId: string | null;
  /** 用户原始指令。 */
  instruction: string;
  /** 本地开始时间（Unix 毫秒），只用于界面显示。 */
  startedAtMs: number;
  /** 事件累积出的可渲染状态。 */
  state: ChatRunState;
  /** 轮询/取消等请求失败原因，与 run 自身的 error 分开。 */
  transportError: string | null;
}

/** 一个独立会话：各自持有 teamserver session_id、草稿、历史与模型选择。 */
export interface AiConversation {
  /** 本地会话 id；与 teamserver 的 session_id 分开，避免切换时混用。 */
  id: string;
  /** teamserver 用来拼接模型上下文的会话 id。 */
  sessionId: string;
  /** 列表标题；首次发送时按指令自动生成。 */
  title: string;
  /** 未发送的输入框草稿。 */
  input: string;
  /** 按时间顺序保存的对话轮次。 */
  turns: ChatTurn[];
  /** 本会话选择的供应商 ID；null 表示使用服务端默认值。 */
  provider: string | null;
  /** 本会话选择的模型；null 表示使用该供应商的默认模型。 */
  model: string | null;
  /** 创建时间（Unix 毫秒），用于列表排序。 */
  createdAtMs: number;
  /** 最近一条消息的时间（Unix 毫秒），用于列表上的时间提示。 */
  updatedAtMs: number;
}

/** localStorage 中保存的完整对话快照（v2：会话列表 + 当前会话）。 */
export interface PersistedAiChat {
  /** 结构版本，当前固定为 AI_CHAT_STORAGE_VERSION。 */
  version: number;
  /** 当前选中的会话 id；恢复后直接回到离开前的会话。 */
  activeId: string;
  /** 所有会话，按创建时间从旧到新排列。 */
  conversations: AiConversation[];
}

/** 读取字符串字段；类型不符时返回 null。 */
function readString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/** 读取可空字符串字段；缺失或类型不符统一返回 null。 */
function readNullableString(value: unknown): string | null {
  return value === null || value === undefined ? null : readString(value);
}

/** 读取非空可选字符串；空串按未选择处理。 */
function readSelection(value: unknown): string | null {
  const text = readNullableString(value);
  if (text === null) return null;
  const trimmed = text.trim();
  return trimmed ? trimmed : null;
}

/** 读取时间戳；非法值回落到 fallback。 */
function readTimestamp(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? Math.floor(value)
    : fallback;
}

/** 判断未知值是否是合法 run 状态。 */
function isRunStatus(value: unknown): value is RunStatus {
  return typeof value === "string" && RUN_STATUSES.includes(value as RunStatus);
}

/** 判断状态是否已经结束。 */
function isTerminalStatus(status: RunStatus): boolean {
  return TERMINAL_STATUSES.includes(status);
}

/** 把任意标题压成单行并限制长度；空标题返回空串，由调用方决定回退文案。 */
function normalizeTitle(value: string): string {
  const line = value.split(/\r?\n/).map((part) => part.trim()).find(Boolean) ?? "";
  const compact = line.replace(/\s+/g, " ");
  if (!compact) return "";
  const chars = Array.from(compact);
  return chars.length > AI_CHAT_TITLE_LIMIT
    ? `${chars.slice(0, AI_CHAT_TITLE_LIMIT).join("")}…`
    : compact;
}

/** 按首条指令生成会话标题；没有有效指令时返回「新会话」。 */
export function titleFromInstruction(instruction: string): string {
  return normalizeTitle(instruction) || "新会话";
}

/** 从历史轮次里找第一条指令生成标题，适合旧版本数据迁移。 */
function titleFromTurns(turns: ChatTurn[], fallback: string): string {
  const first = turns.find((turn) => turn.instruction.trim().length > 0);
  return first === undefined ? fallback : titleFromInstruction(first.instruction);
}

/** 解析一条工具轨迹；字段不完整时丢弃这一条，不影响整轮对话。 */
function parseTool(value: unknown): ToolTrace | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const callId = readString(source.call_id);
  const name = readString(source.name);
  if (callId === null || name === null) return null;
  const ok = source.ok === true || source.ok === false ? source.ok : null;
  const tool: ToolTrace = {
    call_id: callId,
    name,
    input: source.input ?? null,
    ok,
  };
  // 只有服务端真的返回过 content 才保留；undefined 经过 JSON 后本来也会消失。
  if ("content" in source) tool.content = source.content;
  return tool;
}

/** 解析一轮 run 状态；状态字段缺失或非法时整轮丢弃。 */
function parseRunState(value: unknown): ChatRunState | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  if (!isRunStatus(source.status)) return null;

  const tools: ToolTrace[] = [];
  if (Array.isArray(source.tools)) {
    for (const item of source.tools) {
      const tool = parseTool(item);
      if (tool !== null) tools.push(tool);
    }
  }

  return {
    status: source.status,
    text: readString(source.text) ?? "",
    output: readString(source.output) ?? "",
    error: readNullableString(source.error),
    // 令牌绝不从 localStorage 恢复；等待中的 run 交给 store 从服务端重新取。
    pending: null,
    tools,
    lastSeq:
      typeof source.lastSeq === "number" && Number.isFinite(source.lastSeq) && source.lastSeq >= 0
        ? Math.floor(source.lastSeq)
        : 0,
    // 重同步提示允许随本地缓存恢复；缺失时按「没有发生」处理。
    resyncNotice: readNullableString(source.resyncNotice),
  };
}

/** 解析一轮对话；字段不合法时返回 null，调用方跳过该轮。 */
function parseTurn(value: unknown): ChatTurn | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const id = readString(source.id);
  const instruction = readString(source.instruction);
  if (id === null || instruction === null) return null;

  const runId = readNullableString(source.runId);
  const state = parseRunState(source.state);
  if (state === null) return null;

  const startedAtMs = readTimestamp(source.startedAtMs, 0);

  // 关闭程序时启动请求可能还在路上：没有 run id 的“执行中”轮次永远等不到轮询，
  // 恢复时直接标成失败，避免界面永久显示“AI 正在处理…”。
  if (runId === null && !isTerminalStatus(state.status)) {
    state.status = "failed";
    state.error = state.error ?? STALE_START_MESSAGE;
    state.pending = null;
  }

  return {
    id,
    runId,
    instruction,
    startedAtMs,
    state,
    transportError: readNullableString(source.transportError),
  };
}

/** 解析一个会话；id 缺失或轮次全部损坏时仍保留空会话，避免丢草稿与模型选择。 */
function parseConversation(value: unknown): AiConversation | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const id = readString(source.id)?.trim() ?? "";
  if (!id) return null;

  const turns: ChatTurn[] = [];
  if (Array.isArray(source.turns)) {
    for (const item of source.turns) {
      const turn = parseTurn(item);
      if (turn !== null) turns.push(turn);
    }
  }
  const keptTurns = turns.slice(Math.max(0, turns.length - AI_CHAT_TURN_LIMIT));
  const createdAtMs = readTimestamp(source.createdAtMs, keptTurns[0]?.startedAtMs ?? 0);
  const updatedAtMs = readTimestamp(
    source.updatedAtMs,
    keptTurns[keptTurns.length - 1]?.startedAtMs ?? createdAtMs,
  );
  const title = normalizeTitle(readString(source.title) ?? "") || titleFromTurns(keptTurns, "新会话");

  return {
    id,
    sessionId: readString(source.sessionId) ?? "",
    title,
    input: readString(source.input) ?? "",
    turns: keptTurns,
    provider: readSelection(source.provider),
    model: readSelection(source.model),
    createdAtMs,
    updatedAtMs,
  };
}

/** 把旧版 v1 的单会话数据包装成 v2 会话，迁移不丢历史与草稿。 */
function migrateVersionOne(source: Record<string, unknown>): PersistedAiChat | null {
  const turns: ChatTurn[] = [];
  if (Array.isArray(source.turns)) {
    for (const item of source.turns) {
      const turn = parseTurn(item);
      if (turn !== null) turns.push(turn);
    }
  }
  const keptTurns = turns.slice(Math.max(0, turns.length - AI_CHAT_TURN_LIMIT));
  const createdAtMs = keptTurns[0]?.startedAtMs ?? 0;
  const updatedAtMs = keptTurns[keptTurns.length - 1]?.startedAtMs ?? createdAtMs;
  const conversation: AiConversation = {
    id: "legacy-session",
    sessionId: readString(source.sessionId) ?? "",
    title: titleFromTurns(keptTurns, "历史会话"),
    input: readString(source.input) ?? "",
    turns: keptTurns,
    // 旧版没有会话级模型选择，交给新界面按当前状态解析默认值。
    provider: null,
    model: null,
    createdAtMs,
    updatedAtMs,
  };
  return {
    version: AI_CHAT_STORAGE_VERSION,
    activeId: conversation.id,
    conversations: [conversation],
  };
}

/**
 * 解析 localStorage 中的对话快照。
 *
 * 容错策略：整体 JSON 或版本不合法时返回 null；单个会话/轮次字段不合法时
 * 只丢这一项。返回值已经裁剪到数量上限，并且绝不会包含确认令牌。
 * v1 数据会原地迁移为一个标题为历史指令的会话。
 */
export function parseAiChat(raw: string | null): PersistedAiChat | null {
  if (raw === null || !raw.trim()) return null;

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null) return null;

  const source = parsed as Record<string, unknown>;
  if (source.version === 1) return migrateVersionOne(source);
  if (source.version !== AI_CHAT_STORAGE_VERSION) return null;

  const conversations: AiConversation[] = [];
  const seen = new Set<string>();
  if (Array.isArray(source.conversations)) {
    for (const item of source.conversations) {
      const conversation = parseConversation(item);
      if (conversation === null || seen.has(conversation.id)) continue;
      seen.add(conversation.id);
      conversations.push(conversation);
    }
  }
  if (conversations.length === 0) return null;

  // 按创建时间从旧到新排列；列表展示时再倒序，恢复后的顺序保持稳定。
  conversations.sort((left, right) => left.createdAtMs - right.createdAtMs);
  const kept = conversations.slice(
    Math.max(0, conversations.length - AI_CHAT_CONVERSATION_LIMIT),
  );
  const requestedActive = readString(source.activeId) ?? "";
  const activeId = kept.some((conversation) => conversation.id === requestedActive)
    ? requestedActive
    : (kept[kept.length - 1]?.id ?? "");

  return { version: AI_CHAT_STORAGE_VERSION, activeId, conversations: kept };
}

/** 复制一轮状态并清空待确认令牌，保证任何落盘路径都不会泄露 token。 */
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
 */
export function serializeAiChat(activeId: string, conversations: AiConversation[]): string {
  const kept = conversations.slice(
    Math.max(0, conversations.length - AI_CHAT_CONVERSATION_LIMIT),
  );
  const sanitized = kept.map((conversation) => ({
    ...conversation,
    title: normalizeTitle(conversation.title) || titleFromTurns(conversation.turns, "新会话"),
    turns: conversation.turns
      .slice(Math.max(0, conversation.turns.length - AI_CHAT_TURN_LIMIT))
      .map(sanitizeTurn),
  }));
  const effectiveActive = sanitized.some((conversation) => conversation.id === activeId)
    ? activeId
    : (sanitized[sanitized.length - 1]?.id ?? "");
  return JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: effectiveActive,
    conversations: sanitized,
  } satisfies PersistedAiChat);
}
