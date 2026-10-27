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

/** 持久化格式版本；字段结构不兼容时直接丢弃旧数据，避免把脏数据喂给界面。 */
export const AI_CHAT_STORAGE_VERSION = 1;

/** 最多保留的对话轮数；超出后丢弃最旧的，防止 localStorage 无限增长。 */
export const AI_CHAT_TURN_LIMIT = 40;

/** 上次关闭程序时还没拿到 run id 的占位轮次，恢复时要转成明确失败。 */
const STALE_START_MESSAGE = "上次关闭程序时这条指令还没有启动完成，请重新发送";

/** 可以安全落盘的状态集合；用于过滤被手改坏的 JSON。 */
const RUN_STATUSES: readonly RunStatus[] = [
  "running",
  "waiting_confirm",
  "done",
  "failed",
  "cancelled",
];

/** 已有终态的状态集合；用于判断占位轮次是否需要改成失败。 */
const TERMINAL_STATUSES: readonly RunStatus[] = ["done", "failed", "cancelled"];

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

/** localStorage 中保存的完整对话快照。 */
export interface PersistedAiChat {
  /** 结构版本，当前固定为 AI_CHAT_STORAGE_VERSION。 */
  version: number;
  /** 服务端会话 id；恢复后继续用它保持模型上下文。 */
  sessionId: string;
  /** 未发送的输入框草稿。 */
  input: string;
  /** 按时间顺序保存的对话轮次。 */
  turns: ChatTurn[];
}

/** 读取字符串字段；类型不符时返回 null。 */
function readString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/** 读取可空字符串字段；缺失或类型不符统一返回 null。 */
function readNullableString(value: unknown): string | null {
  return value === null || value === undefined ? null : readString(value);
}

/** 判断未知值是否是合法 run 状态。 */
function isRunStatus(value: unknown): value is RunStatus {
  return typeof value === "string" && RUN_STATUSES.includes(value as RunStatus);
}

/** 判断状态是否已经结束。 */
function isTerminalStatus(status: RunStatus): boolean {
  return TERMINAL_STATUSES.includes(status);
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

  const startedAtMs =
    typeof source.startedAtMs === "number" && Number.isFinite(source.startedAtMs)
      ? source.startedAtMs
      : 0;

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

/**
 * 解析 localStorage 中的对话快照。
 *
 * 容错策略：整体 JSON 或版本不合法时返回 null；单轮字段不合法时只丢这一轮。
 * 返回值已经裁剪到 AI_CHAT_TURN_LIMIT，并且绝不会包含确认令牌。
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
  if (source.version !== AI_CHAT_STORAGE_VERSION) return null;

  const turns: ChatTurn[] = [];
  if (Array.isArray(source.turns)) {
    for (const item of source.turns) {
      const turn = parseTurn(item);
      if (turn !== null) turns.push(turn);
    }
  }

  // 只保留最近的轮次：旧记录即使很多，也不允许把 localStorage 撑满。
  const keptTurns = turns.slice(Math.max(0, turns.length - AI_CHAT_TURN_LIMIT));
  return {
    version: AI_CHAT_STORAGE_VERSION,
    sessionId: readString(source.sessionId) ?? "",
    input: readString(source.input) ?? "",
    turns: keptTurns,
  };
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
export function serializeAiChat(sessionId: string, input: string, turns: ChatTurn[]): string {
  const keptTurns = turns
    .slice(Math.max(0, turns.length - AI_CHAT_TURN_LIMIT))
    .map(sanitizeTurn);
  return JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    sessionId,
    input,
    turns: keptTurns,
  } satisfies PersistedAiChat);
}