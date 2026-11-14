//! 会话持久化：localStorage 读写、配额回退、按上限裁剪。
//!
//! 全部函数显式接收会话列表与当前会话 id，不读取模块级变量，避免与状态
//! 模块形成循环依赖，也便于单测直接调用。

import {
  AI_CHAT_CONVERSATION_LIMIT,
  AI_CHAT_STORAGE_KEY,
  AI_CHAT_TURN_LIMIT,
  parseAiChat,
  serializeAiChat,
} from "../chatState/index.ts";
import type { AiConversation, PersistedAiChat } from "../chatState/types.ts";

/** localStorage 配额不足时依次尝试的会话数上限。 */
const PERSIST_CONVERSATION_FALLBACKS: readonly number[] = [
  AI_CHAT_CONVERSATION_LIMIT,
  10,
  5,
  2,
  1,
];

/** localStorage 配额不足时依次尝试的单会话轮次上限。 */
const PERSIST_TURN_FALLBACKS: readonly number[] = [AI_CHAT_TURN_LIMIT, 20, 10, 5, 1, 0];

/** 从 localStorage 读取上次关闭程序时的会话；不可用时返回 null。 */
// 读取失败一律当首次打开：JSON 损坏、schema 升级、隐私模式都可能抛异常，
// 这些情况都不该阻止用户开始新会话。
// 反序列化细节在 chatState/parse 里，本文件只负责接触存储介质。
export function readPersisted(): PersistedAiChat | null {
  if (typeof window === "undefined") return null;
  try {
    return parseAiChat(window.localStorage.getItem(AI_CHAT_STORAGE_KEY));
  } catch {
    // 隐私模式或存储被禁用时按首次打开处理，不影响本次使用。
    return null;
  }
}

/** 按上限裁剪会话；正在使用的会话必须保留，即使它创建得最早。 */
// 裁剪策略是「保活跃 + 保最新」：活跃会话即使创建得最早也必须留下，
// 其余按创建时间升序取尾部，保证留下的总是最近那批。
// 返回新数组，不修改入参，调用方可以继续安全持有旧引用。
export function trimForLimit(
  list: AiConversation[],
  activeId: string,
  max: number,
): AiConversation[] {
  if (list.length <= max) return list;
  const sorted = [...list].sort((left, right) => left.createdAtMs - right.createdAtMs);
  const active = sorted.find((conversation) => conversation.id === activeId);
  if (active === undefined) return sorted.slice(-max);
  const others = sorted.filter((conversation) => conversation.id !== active.id);
  return [active, ...others.slice(Math.max(0, others.length - (max - 1)))];
}

/** 写入 localStorage；配额不足时逐步丢弃旧会话/旧轮次，保证近期数据能落盘。 */
// 两重降级：外层减少会话数，内层减少单会话轮次；
// 某一组参数写入成功就立刻返回，不再尝试更小的快照。
// 全部组合都失败（例如存储被禁用）时静默放弃，界面照常可用，
// 代价只是重启后丢失历史。
export function persistChat(conversations: AiConversation[], activeId: string): void {
  if (typeof window === "undefined") return;

  for (const conversationLimit of PERSIST_CONVERSATION_FALLBACKS) {
    // 先按会话数裁剪，再按轮次裁剪；顺序不能反，否则可能留下
    // 大量小会话而挤掉正在使用的那一个。
    const kept = trimForLimit(conversations, activeId, conversationLimit);
    for (const turnLimit of PERSIST_TURN_FALLBACKS) {
      try {
        // 只保留最近若干轮：轮次越少序列化体积越小，
        // 具体降级顺序由 PERSIST_TURN_FALLBACKS 决定。
        const condensed = kept.map((conversation) => ({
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
