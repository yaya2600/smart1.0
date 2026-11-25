//! AI 对话持久化的常量：存储键、版本、数量上限、可接受的状态集合。
//!
//! 所有上限都在这里集中定义，解析与序列化共用同一组数字，避免两处漂移。
//! 版本号只增不减；读取旧版本时由 parse 层做迁移或丢弃。

import type { RunStatus } from "../../aiRunTypes.ts";

/** localStorage 键名：与其他本机数据保持 `smartlink.*` 前缀。 */
export const AI_CHAT_STORAGE_KEY = "smartlink.ai-chat.state";

/** 持久化格式版本；v2 起支持多个独立会话，v3 增加排队指令。 */
export const AI_CHAT_STORAGE_VERSION = 3;

/** 仍可读取的旧版本；v2 只缺 `queue` 字段，补空数组即可。 */
export const AI_CHAT_LEGACY_STORAGE_VERSIONS: readonly number[] = [2];

/** 最多保留的会话数；超出后丢弃最旧的，防止 localStorage 无限增长。 */
export const AI_CHAT_CONVERSATION_LIMIT = 20;

/** 每个会话最多保留的对话轮数；超出后丢弃最旧的。 */
export const AI_CHAT_TURN_LIMIT = 40;

/** 每个会话最多保留的排队指令数；超出后丢弃最早的，防止队列无限增长。 */
export const AI_CHAT_QUEUE_LIMIT = 10;

/** 自动生成会话标题时保留的字符数；只影响列表宽度，不截断消息正文。 */
export const AI_CHAT_TITLE_LIMIT = 18;

/** 上次关闭程序时还没拿到 run id 的占位轮次，恢复时要转成明确失败。 */
export const STALE_START_MESSAGE = "上次关闭程序时这条指令还没有启动完成，请重新发送";

/** 可以安全落盘的状态集合；用于过滤被手改坏的 JSON。 */
export const RUN_STATUSES: readonly RunStatus[] = [
  "queued",
  "running",
  "suspended",
  "completed",
  "done",
  "failed",
  "cancelled",
];

/**
 * 旧版缓存里的状态编码 → 当前可接受状态。
 *
 * `awaiting_approval` / `waiting_confirm` 曾用于人工确认流程，该流程已删除；
 * 读到旧数据时降级为 `failed`，既不整份丢弃历史，也不会让界面停在无人处理的中间态。
 */
export const LEGACY_RUN_STATUS_MAP: Readonly<Record<string, RunStatus>> = {
  awaiting_approval: "failed",
  waiting_confirm: "failed",
};

/** 已有终态的状态集合；用于判断占位轮次是否需要改成失败。 */
export const TERMINAL_STATUSES: readonly RunStatus[] = ["completed", "done", "failed", "cancelled"];
