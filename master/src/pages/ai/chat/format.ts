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

/**
 * 单轮耗时：只在轮次结束后显示。
 *
 * 秒级就够，避免毫秒数字跳动干扰阅读；一分钟以上补「分」，让长任务一眼
 * 看出量级。非法时长（负数 / NaN）返回空串，调用方据此不渲染。
 */
export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "";
  if (ms < 1000) return "不到 1 秒";
  const totalSeconds = Math.floor(ms / 1000);
  if (totalSeconds < 60) return `${totalSeconds} 秒`;
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes} 分 ${String(seconds).padStart(2, "0")} 秒`;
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
export type ConversationBadgeTone = "info" | "ok" | "bad" | "idle";

/** 语义色档 → Tailwind 类；颜色全部来自 index.css 的语义 token。 */
export const CONVERSATION_BADGE_CLASS: Record<ConversationBadgeTone, string> = {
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

/** 侧栏状态胶囊：优先显示执行中，其次是启动中。 */
// 徽标只能显示一个状态，这里按「执行中 > 启动中 > 服务端状态」排序。
export function conversationBadge(conversation: AiConversationSummary): {
  label: string;
  tone: ConversationBadgeTone;
} | null {
  // 运行中与启动中都算「正在动」，共用进行中的蓝色。
  if (conversation.running) return { label: "执行中", tone: "info" };
  if (conversation.sending) return { label: "启动中", tone: "info" };
  // 其余状态直接翻译文案，颜色由状态本身决定。
  if (conversation.status !== null) {
    return { label: statusLabel(conversation.status), tone: statusTone(conversation.status) };
  }
  return null;
}
