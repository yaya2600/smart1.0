//! AI 事件桥：把 Rust 推送的 `ai:token` / `agent:event` 落到对应轮次上。
//!
//! 通道来自 `../events.ts`，但必须惰性加载：浏览器预览与 node 单测里没有
//! Tauri runtime，静态导入会在模块求值阶段就抛错。订阅失败时保持静默，
//! 会话推进改由命令返回的快照校正，界面不会因此白屏。
//!
//! 事件按 `run_id` 定位轮次，`seq` 去重由 `applyRunEvents` 负责。

import type { RunEvent } from "../../aiRunTypes.ts";
import type { ChatTurn } from "../chatState/types.ts";
import { applyRunEvents, isTerminal } from "../runEvents.ts";
import { runNextQueued } from "./actions.ts";
import { updateTurn } from "./mutate.ts";
import { findConversation, getConversations, getStarted } from "./state.ts";

/** 流式 token 在 run 事件里的类型名；与 Rust 侧 `text_delta` 对齐。 */
const TOKEN_EVENT_TYPE = "text_delta";

/** 事件桥是否已经建立；只订阅一次，失败也不重试。 */
let bridgeStarted = false;

/** token 事件的载荷；字段名取自 Rust 侧序列化结果。 */
interface TokenPayload {
  /** run ID，定位轮次用。 */
  run_id?: unknown;
  /** 兼容 camelCase 的写法。 */
  runId?: unknown;
  /** 事件序号，用于去重。 */
  seq?: unknown;
  /** 增量文本。 */
  text?: unknown;
}

/** 会话域事件的载荷；只关心 AI run 相关的那部分。 */
interface AgentEventPayload {
  /** run ID，定位轮次用。 */
  run_id?: unknown;
  /** 兼容 camelCase 的写法。 */
  runId?: unknown;
  /** 事件类型，与 `RunEvent.type` 同名。 */
  type?: unknown;
  /** 事件序号。 */
  seq?: unknown;
}

/** 读取字符串字段；非字符串返回 null。 */
function readString(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

/** 读取数字字段；非有限数字返回 null。 */
function readNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

/** 按 run ID 找到所在的会话与轮次；找不到说明事件迟到或会话已删。 */
function locateTurn(runId: string): { conversationId: string; turnId: string } | null {
  for (const conversation of getConversations()) {
    const turn = conversation.turns.find((item) => item.runId === runId);
    if (turn !== undefined) return { conversationId: conversation.id, turnId: turn.id };
  }
  return null;
}

/**
 * 应用一条 run 事件。
 *
 * 终态之后的迟到增量直接丢弃，避免界面从「已完成」倒回「执行中」；
 * 但 `done` / `error` 必须放行：后端结束顺序固定为
 * `Status{completed}` → `Done{output}`，状态先落终态，如果把紧随其后的
 * `done` 一并拦掉，最终全文就永远写不进来，界面只剩流式中途的半截文本。
 *
 * 重复与乱序由 `applyRunEvents` 的 seq 去重兜住，且 `done` / `error` 只会
 * 把状态写成终态、不会倒回活跃态，因此放行收尾事件没有回退风险。
 *
 * 落盘只在终态发生，流式增量只刷新界面。
 */
export function dispatchRunEvent(runId: string, event: RunEvent): void {
  const place = locateTurn(runId);
  if (place === null) return;
  const current = findConversation(place.conversationId)?.turns.find((turn) => turn.id === place.turnId);
  if (current === undefined) return;
  // 终态后只放行携带最终结果的收尾事件；其它增量一律按迟到帧丢弃。
  if (isTerminal(current.state.status) && event.type !== "done" && event.type !== "error") return;

  // 终态跃迁只发生一次：`Status{completed}` 之后的 `Done` 仍在终态上收尾，
  // 若按「当前是终态」判断会把同一条排队指令续发两遍。
  const wasTerminal = isTerminal(current.state.status);
  const nextState = applyRunEvents(current.state, [event]);
  updateTurn(
    place.conversationId,
    place.turnId,
    (turn) => ({
      ...turn,
      state: nextState,
      transportError: null,
      // 只在第一次进入终态时落时间；后续 done 收尾不覆盖，保持首帧耗时。
      endedAtMs: isTerminal(nextState.status) ? (turn.endedAtMs ?? Date.now()) : turn.endedAtMs,
    }),
    undefined,
    isTerminal(nextState.status),
  );
  if (!wasTerminal && isTerminal(nextState.status)) {
    // 续发失败（供应商掉了等）时指令留在队列里，用户可修复后手动处理。
    void runNextQueued(place.conversationId);
  }
}

/** 处理 `ai:token` 载荷：`{ run_id, seq, text }` → `text_delta` 事件。 */
export function handleTokenPayload(payload: unknown): void {
  if (payload === null || typeof payload !== "object") return;
  const record = payload as TokenPayload;
  const runId = readString(record.run_id) ?? readString(record.runId);
  const text = readString(record.text);
  const seq = readNumber(record.seq);
  if (runId === null || text === null || seq === null) return;
  dispatchRunEvent(runId, { seq, type: TOKEN_EVENT_TYPE, text });
}

/** 处理 `agent:event` 载荷：AI 相关部分与 `RunEvent` 同形，原样应用。 */
export function handleAgentPayload(payload: unknown): void {
  if (payload === null || typeof payload !== "object") return;
  const record = payload as AgentEventPayload;
  const runId = readString(record.run_id) ?? readString(record.runId);
  const seq = readNumber(record.seq);
  const type = readString(record.type);
  if (runId === null || seq === null || type === null) return;
  // 载荷其余字段由 Rust 侧按枚举序列化，与 `RunEvent` 的联合类型一致。
  dispatchRunEvent(runId, { ...(record as object), seq, type } as RunEvent);
}

/**
 * 建立事件桥；重复调用无副作用。
 *
 * 必须在 `markStarted()` 之后调用：未初始化时不订阅，避免后台偷偷占用通道。
 */
export async function startAiEventBridge(): Promise<void> {
  if (bridgeStarted || !getStarted()) return;
  bridgeStarted = true;
  try {
    const { onAiToken, onAgentEvent } = await import("../../events.ts");
    await onAiToken<unknown>(handleTokenPayload);
    await onAgentEvent<unknown>(handleAgentPayload);
  } catch {
    // 非 Tauri 环境没有事件通道：保持静默，命令返回的快照仍然能推进界面。
  }
}

/** 判断事件桥是否已经建立；仅测试与诊断使用。 */
export function isEventBridgeStarted(): boolean {
  return bridgeStarted;
}

/** 供测试注入的占位类型出口；避免未使用 import 报错。 */
export type BridgeTurn = ChatTurn;
