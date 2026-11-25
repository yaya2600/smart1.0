//! 会话侧栏的过滤与按日分组：纯函数，不碰 React 与仓库状态。
//!
//! 分组用本地时区零点做边界，「今天 / 昨天 / 更早」三段覆盖全部会话；
//! 搜索只匹配标题，大小写不敏感，空查询原样返回。

import type { AiConversationSummary } from "../../../lib/aiChatStore";

/** 一个分组的标题与成员；成员保持传入顺序（仓库已按最近活动倒序）。 */
export interface ConversationGroup {
  /** 分组标题，直接显示在列表里。 */
  label: string;
  /** 该组会话，顺序与入参一致。 */
  items: AiConversationSummary[];
}

/** 分组标题；顺序即渲染顺序。 */
const GROUP_LABELS = ["今天", "昨天", "更早"] as const;

/** 一天的毫秒数；只用于比较日期差，不参与时间格式化。 */
const DAY_MS = 24 * 60 * 60 * 1000;

/**
 * 把时间戳归到三档：0=今天、1=昨天、2=更早。
 *
 * 非法值与 0 直接落到「更早」，避免 1970 年或 NaN 被误判成今天；
 * 未来时间（时钟回拨）按今天处理，不另开一档。
 */
function dayOffset(ms: number, todayStartMs: number): number {
  if (!Number.isFinite(ms) || ms <= 0) return 2;
  const target = new Date(ms);
  target.setHours(0, 0, 0, 0);
  const diff = todayStartMs - target.getTime();
  if (diff < DAY_MS) return 0;
  if (diff < 2 * DAY_MS) return 1;
  return 2;
}

/** 取「今天零点」的时间戳；nowMs 由调用方传入，便于测试固定时钟。 */
function startOfToday(nowMs: number): number {
  const today = new Date(nowMs);
  today.setHours(0, 0, 0, 0);
  return today.getTime();
}

/** 按标题过滤；空查询返回原数组，避免每次渲染都复制一份。 */
export function filterConversations(list: AiConversationSummary[], query: string): AiConversationSummary[] {
  const keyword = query.trim().toLowerCase();
  if (keyword.length === 0) return list;
  return list.filter((conversation) => conversation.title.toLowerCase().includes(keyword));
}

/** 分组；空组不返回，列表为空时得到空数组。 */
export function groupConversations(list: AiConversationSummary[], nowMs: number): ConversationGroup[] {
  const todayStartMs = startOfToday(nowMs);
  const buckets: AiConversationSummary[][] = [[], [], []];
  for (const conversation of list) {
    buckets[dayOffset(conversation.updatedAtMs, todayStartMs)].push(conversation);
  }
  return GROUP_LABELS.map((label, index) => ({ label, items: buckets[index] })).filter(
    (group) => group.items.length > 0,
  );
}
