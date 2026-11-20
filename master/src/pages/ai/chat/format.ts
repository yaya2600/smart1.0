//! AI 对话页的纯展示辅助：时间格式与会话状态胶囊。
//!
//! 这些函数不碰状态，只把数值翻译成界面文案，单独成文件便于复用与单测。

import type { AiConversationSummary } from "../../../lib/aiChatStore";
import type { RunStatus } from "../../../lib/aiRunTypes";
import { statusLabel } from "../../../lib/aiRun";

/** 消息气泡头部的时间：只到秒，避免挤占内容宽度。 */
// 时间戳可能来自本地时钟，也可能来自服务端；两者都可能出现非法值，
// 所以先判 `Number.isNaN`，避免 "Invalid Date" 直接漏到界面上。
// 固定 zh-CN 与 24 小时制，保证界面与日志的时间读法一致。
export function formatTime(ms: number): string {
  const date = new Date(ms);
  return Number.isNaN(date.getTime()) ? "--:--:--" : date.toLocaleTimeString("zh-CN", { hour12: false });
}

/** 会话列表的短时间：同一天只显示时分，跨天补上日期。 */
// 会话列表只需要「大致什么时候」，固定月-日 时:分即可；
// 时间戳为 0 或非法时统一显示「刚刚」，避免出现 1970 年。
export function formatConversationTime(ms: number): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime()) || ms <= 0) return "刚刚";
  return date.toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/**
 * 状态胶囊的语义色档。
 *
 * 组件只认这五个词，不再把状态值拼进 CSS 类名：
 * 旧实现拼出的 `.is-running` 在样式表里根本不存在，导致「执行中」没有颜色。
 */
export type ConversationBadgeTone = "warn" | "info" | "ok" | "bad" | "idle";

/** 语义色档 → Tailwind 类；颜色全部来自 index.css 的语义 token。 */
export const CONVERSATION_BADGE_CLASS: Record<ConversationBadgeTone, string> = {
  // 需要人工介入：待确认、缺密钥等
  warn: "bg-warning-soft text-warning",
  // 进行中：排队、执行、启动
  info: "bg-accent-soft text-primary",
  // 正常结束
  ok: "bg-success-soft text-success",
  // 失败
  bad: "bg-danger-soft text-danger-strong",
  // 中性：挂起、取消、无活动
  idle: "bg-surface-3 text-text-3",
};

/** 服务端 run 状态 → 语义色档。 */
// 联合类型已穷举；末尾的 default 只是给未来新增状态留一个安全的兜底。
function statusTone(status: RunStatus): ConversationBadgeTone {
  switch (status) {
    case "queued":
    case "running":
      return "info";
    case "awaiting_approval":
    case "waiting_confirm":
      return "warn";
    case "completed":
    case "done":
      return "ok";
    case "failed":
      return "bad";
    case "suspended":
    case "cancelled":
      return "idle";
    default:
      return "idle";
  }
}

/** 侧栏状态胶囊：优先显示需要操作的待确认，其次是执行中。 */
// 徽标只能显示一个状态，这里按「待确认 > 执行中 > 启动中 > 服务端状态」排序，
// 保证需要人工介入的会话不会被其他状态盖住。
export function conversationBadge(conversation: AiConversationSummary): {
  label: string;
  tone: ConversationBadgeTone;
} | null {
  // 待确认优先级最高：它需要人工介入，不能被执行中状态掩盖。
  if (conversation.waitingConfirm) return { label: "待确认", tone: "warn" };
  // 运行中与启动中都算「正在动」，共用进行中的蓝色。
  if (conversation.running) return { label: "执行中", tone: "info" };
  if (conversation.sending) return { label: "启动中", tone: "info" };
  // 其余状态直接翻译文案，颜色由状态本身决定。
  if (conversation.status !== null) {
    return { label: statusLabel(conversation.status), tone: statusTone(conversation.status) };
  }
  return null;
}
