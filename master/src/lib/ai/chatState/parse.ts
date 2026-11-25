//! localStorage 快照的解析与容错：坏字段只丢一项，不整份放弃。
//!
//! 解析分四层：标量读取 → 工具轨迹 → 单轮状态 → 会话/整份快照。每层只
//! 对自己负责的字段做校验，上层遇到 null 就跳过该项，保证一条坏数据不会
//! 连带丢掉整份历史。

import type { ChatRunState, RunStatus, ToolTrace, UsageSummary } from "../../aiRunTypes.ts";

import {
  AI_CHAT_CONVERSATION_LIMIT,
  AI_CHAT_STORAGE_VERSION,
  AI_CHAT_TURN_LIMIT,
  LEGACY_RUN_STATUS_MAP,
  RUN_STATUSES,
  STALE_START_MESSAGE,
  TERMINAL_STATUSES,
} from "./constants.ts";
import { normalizeTitle, titleFromTurns } from "./title.ts";
import type { AiConversation, ChatTurn, PersistedAiChat } from "./types.ts";

/** 读取字符串字段；类型不符时返回 null。 */
function readString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/**
 * 读取可空字符串字段；缺失或类型不符统一返回 null。
 * 与 readString 分开是为了让「真的没有值」和「值类型不对」走同一条路径。
 */
function readNullableString(value: unknown): string | null {
  return value === null || value === undefined ? null : readString(value);
}

/**
 * 读取非空可选字符串；空串按未选择处理。
 * provider / model 用这个读取器：旧数据可能存了空白字符串，不能让界面
 * 把它当成有效的供应商 id。
 */
function readSelection(value: unknown): string | null {
  const text = readNullableString(value);
  if (text === null) return null;
  const trimmed = text.trim();
  return trimmed ? trimmed : null;
}

/**
 * 读取时间戳；非法值回落到 fallback。
 * 只接受有限非负数并向下取整，防止手改 JSON 写入 NaN / Infinity 后排序错乱。
 */
function readTimestamp(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : fallback;
}

/**
 * 把未知值归一成 run 状态；旧编码降级为失败，其余未知值拒绝。
 *
 * 旧缓存里的 `awaiting_approval` / `waiting_confirm` 已不再有对应流程，
 * 直接映射为 `failed`，避免整份历史因一个字段被丢弃。
 */
function normalizeRunStatus(value: unknown): RunStatus | null {
  if (typeof value !== "string") return null;
  if (RUN_STATUSES.includes(value as RunStatus)) return value as RunStatus;
  return LEGACY_RUN_STATUS_MAP[value] ?? null;
}

/**
 * 读取 token 计数；只接受有限非负数并向下取整。
 * 负数与 NaN 一律按「没有这个字段」处理，避免进度条算出负宽度。
 */
function readCount(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : undefined;
}

/**
 * 解析用量摘要；坏单项只丢自己，整份都没有可用字段时返回 undefined。
 *
 * 老服务端不发 usage，历史快照也可能缺这一项；界面按「不显示用量条」处理。
 * 这里不做单位换算，token 与美元原样交给展示层。
 */
function parseUsage(value: unknown): UsageSummary | undefined {
  if (typeof value !== "object" || value === null) return undefined;
  const source = value as Record<string, unknown>;
  const usage: UsageSummary = {};

  // 档位是给人看的标签（standard / extended / deep），空串按缺失处理。
  if (typeof source.tier === "string" && source.tier.trim()) usage.tier = source.tier.trim();
  const effective = readCount(source.effective_input_tokens);
  if (effective !== undefined) usage.effective_input_tokens = effective;
  const input = readCount(source.input_tokens);
  if (input !== undefined) usage.input_tokens = input;
  const output = readCount(source.output_tokens);
  if (output !== undefined) usage.output_tokens = output;
  const cached = readCount(source.cached_input_tokens);
  if (cached !== undefined) usage.cached_input_tokens = cached;
  // 费用允许为 0（未配置单价），但拒绝负数与 NaN。
  if (
    typeof source.estimated_cost_usd === "number" &&
    Number.isFinite(source.estimated_cost_usd) &&
    source.estimated_cost_usd >= 0
  ) {
    usage.estimated_cost_usd = source.estimated_cost_usd;
  }

  return Object.keys(usage).length > 0 ? usage : undefined;
}

/** 判断状态是否已经结束；复用于占位轮次的失败改写。 */
function isTerminalStatus(status: RunStatus): boolean {
  return TERMINAL_STATUSES.includes(status);
}

/**
 * 解析一条工具轨迹；字段不完整时丢弃这一条，不影响整轮对话。
 *
 * call_id 与 name 是配对和展示的最小依赖；缺任一项就无法还原卡片。
 * ok 只接受布尔值，其余（包括旧数据的 "true" 字符串）统一按「结果未知」。
 */
function parseTool(value: unknown): ToolTrace | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const callId = readString(source.call_id);
  const name = readString(source.name);
  if (callId === null || name === null) return null;
  const ok = source.ok === true || source.ok === false ? source.ok : null;
  const tool: ToolTrace = { call_id: callId, name, input: source.input ?? null, ok };
  // 只有服务端真的返回过 content 才保留；undefined 经过 JSON 后本来也会消失。
  if ("content" in source) tool.content = source.content;
  return tool;
}

/**
 * 解析一轮 run 状态；状态字段缺失或非法时整轮丢弃。
 */
function parseRunState(value: unknown): ChatRunState | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const status = normalizeRunStatus(source.status);
  if (status === null) return null;

  // 工具数组逐项解析，坏项跳过；顺序保持原始事件顺序。
  const tools: ToolTrace[] = [];
  if (Array.isArray(source.tools)) {
    for (const item of source.tools) {
      const tool = parseTool(item);
      if (tool !== null) tools.push(tool);
    }
  }

  const usage = parseUsage(source.usage);

  const state: ChatRunState = {
    status,
    // 文本字段损坏时退回空串，界面仍能显示状态与工具卡片。
    text: readString(source.text) ?? "",
    // 思考流只用于展示；本地缓存缺失时按空处理，不影响正文。
    reasoning: readString(source.reasoning) ?? "",
    output: readString(source.output) ?? "",
    error: readNullableString(source.error),
    tools,
    // 事件游标必须是非负整数；损坏时归零，后续事件会自然重放。
    lastSeq:
      typeof source.lastSeq === "number" && Number.isFinite(source.lastSeq) && source.lastSeq >= 0
        ? Math.floor(source.lastSeq)
        : 0,
    // 重同步提示允许随本地缓存恢复；缺失时按「没有发生」处理。
    resyncNotice: readNullableString(source.resyncNotice),
  };
  // 只有真的解析出字段才挂上 usage，避免 JSON 里多出一个 undefined 键。
  if (usage !== undefined) state.usage = usage;
  return state;
}

/**
 * 解析一轮对话；字段不合法时返回 null，调用方跳过该轮。
 *
 * 没有 run id 的非终态轮次说明启动请求在关闭程序时丢了；恢复时直接
 * 标成失败并写入可操作提示，避免界面永久停在「AI 正在处理…」。
 */
function parseTurn(value: unknown): ChatTurn | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const id = readString(source.id);
  const instruction = readString(source.instruction);
  if (id === null || instruction === null) return null;

  const runId = readNullableString(source.runId);
  const state = parseRunState(source.state);
  if (state === null) return null;

  // 关闭程序时启动请求可能还在路上：没有 run id 的「执行中」轮次永远等不到
  // 推送，恢复时直接标成失败，避免界面永久显示「AI 正在处理…」。
  if (runId === null && !isTerminalStatus(state.status)) {
    state.status = "failed";
    state.error = state.error ?? STALE_START_MESSAGE;
  }

  return {
    id,
    runId,
    instruction,
    // 缺失的起始时间按 0 处理；排序时自然排在最旧。
    startedAtMs: readTimestamp(source.startedAtMs, 0),
    state,
    transportError: readNullableString(source.transportError),
  };
}

/**
 * 解析一个会话；id 缺失时丢弃，轮次损坏时仍保留草稿与模型选择。
 *
 * 标题为空时从历史指令重新推导；时间戳缺失时依次回落到首轮、末轮时间，
 * 保证会话列表的排序始终有依据。
 */
function parseConversation(value: unknown): AiConversation | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Record<string, unknown>;
  const id = readString(source.id)?.trim() ?? "";
  if (!id) return null;

  // 只保留最近的 N 轮；被裁掉的旧轮次不参与标题与时间戳推导。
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

  return {
    id,
    // 旧数据可能没有 session_id；空串表示尚未与 Rust 侧建立会话。
    sessionId: readString(source.sessionId) ?? "",
    title: normalizeTitle(readString(source.title) ?? "") || titleFromTurns(keptTurns, "新会话"),
    input: readString(source.input) ?? "",
    turns: keptTurns,
    provider: readSelection(source.provider),
    model: readSelection(source.model),
    createdAtMs,
    updatedAtMs,
  };
}

/**
 * 把旧版 v1 的单会话数据包装成 v2 会话，迁移不丢历史与草稿。
 *
 * v1 没有会话 id 与模型选择：固定使用 `legacy-session` 作为 id，模型交给
 * 新界面按当前供应商目录解析默认值。迁移只发生一次，之后按 v2 写入。
 */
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
 * 只丢这一项。返回值已经裁剪到数量上限。
 * v1 数据会原地迁移为一个标题取自历史指令的会话。
 *
 * 会话按 id 去重，防止同一份数据被并发写入两次后出现重复条目；排序按
 * 创建时间升序，UI 需要倒序时自行反转。
 */
export function parseAiChat(raw: string | null): PersistedAiChat | null {
  if (raw === null || !raw.trim()) return null;

  // JSON 整体损坏（手改、截断）只能整份放弃，没有可恢复的粒度。
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null) return null;

  const source = parsed as Record<string, unknown>;
  if (source.version === 1) return migrateVersionOne(source);
  // 未来版本不猜测字段含义，直接当作没有缓存处理。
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
  // 全部会话都损坏时返回 null，让上层走「新建会话」的正常路径。
  if (conversations.length === 0) return null;

  // 按创建时间从旧到新排列；列表展示时再倒序，恢复后的顺序保持稳定。
  conversations.sort((left, right) => left.createdAtMs - right.createdAtMs);
  const kept = conversations.slice(Math.max(0, conversations.length - AI_CHAT_CONVERSATION_LIMIT));
  // activeId 指向被裁掉的会话时回落到最后一条，保证选中项一定存在。
  const requestedActive = readString(source.activeId) ?? "";
  const activeId = kept.some((conversation) => conversation.id === requestedActive)
    ? requestedActive
    : (kept[kept.length - 1]?.id ?? "");

  return { version: AI_CHAT_STORAGE_VERSION, activeId, conversations: kept };
}
