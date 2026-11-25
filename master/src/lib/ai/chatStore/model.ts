//! 会话与轮次的基础构造：id、空会话、空状态、错误文案。
//!
//! 这里只依赖类型和 run 的纯函数，不碰模块级状态，供上层仓库直接复用。

import { EMPTY_RUN_STATE } from "../runEvents.ts";
import { describeInvokeError } from "../runApi.ts";
import type { ChatRunState } from "../../aiRunTypes.ts";
import type { AiConversation } from "../chatState/types.ts";

/** 新建会话的默认标题；首次发送时按指令替换。 */
const NEW_CONVERSATION_TITLE = "新会话";

/** 兜底错误文案；调用方拿不到任何可读信息时使用。 */
const FALLBACK_ERROR_MESSAGE = "请求失败，请重试";

/** 生成会话或本地轮次 id；非安全上下文没有 randomUUID 时退回时间戳加随机数。 */
// 优先用 `crypto.randomUUID`：碰撞概率可忽略，适合做会话与轮次的稳定键。
// 老浏览器或非安全上下文没有该 API 时退回「前缀-时间戳-随机数」，只保证本机唯一。
export function newLocalId(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `${prefix}-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

/** 新建一个空会话；每个会话都有独立的 Rust 侧上下文。 */
// 会话 id 只在界面侧使用；sessionId 才是 Rust 侧上下文的键，两者不能混用。
export function createConversation(provider: string | null, model: string | null): AiConversation {
  const now = Date.now();
  return {
    id: newLocalId("conversation"),
    sessionId: newLocalId("session"),
    title: NEW_CONVERSATION_TITLE,
    input: "",
    turns: [],
    // 新会话从空队列开始，用户发送时才会追加。
    queue: [],
    provider,
    model,
    createdAtMs: now,
    updatedAtMs: now,
  };
}

/** 新建一轮空白状态；tools 单独给数组，避免多个 turn 共享同一引用。 */
export function emptyState(): ChatRunState {
  return { ...EMPTY_RUN_STATE, tools: [] };
}

/** 把 invoke 抛出的任意异常还原成可读中文，不再依赖 HTTP 错误解析。 */
// invoke 的错误对象形状不固定，统一交给 runApi 翻译，这里只补默认文案。
export function describeError(caught: unknown): string {
  return describeInvokeError(caught) || FALLBACK_ERROR_MESSAGE;
}

/** 是否使用默认标题；发送首条指令与会话重命名都会用到。 */
// 只有仍是「新会话」的标题才允许被首条指令覆盖，用户改过名字就保持原样。
export function isDefaultTitle(title: string): boolean {
  return title === NEW_CONVERSATION_TITLE;
}

/** 默认标题常量出口；避免调用方重复写字符串字面量。 */
export const DEFAULT_CONVERSATION_TITLE = NEW_CONVERSATION_TITLE;
