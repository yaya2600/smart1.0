//! Tauri 事件桥（v2 单进程版）。
//!
//! Rust 侧的推送路径有两条，都走 `app.emit`：
//! - `core.bus`（`broadcast<OperatorMessage>`）→ 事件名 `agent:event`
//!   （`AgentResponse` 已拍平成 `task_id` / `response_type` 等字段，其余保留 Havoc 信封）
//! - `core.ai` 的流式 token → 事件名 `ai:token`
//!
//! 前端只订阅这两个名字，不再有 WebSocket / SSE / EventSource。

/** 取消订阅函数，调用后立即停止接收该事件。 */
export type Unlisten = () => void;

/** 会话域事件的事件名：状态跃迁、任务结果、loot 变化都从这里来。 */
export const AGENT_EVENT = "agent:event";

/** AI 流式 token 的事件名。 */
export const AI_TOKEN_EVENT = "ai:token";

/** 远程会话列表快照的事件名（SSH / RDP 变更时后端实时推送，替代前端 1s 轮询）。 */
export const REMOTE_SESSIONS_EVENT = "remote:sessions";

/** 运行日志文件更新事件名（后端写日志时按 250ms 合并推送，替代日志页定时轮询）。 */
export const LOG_UPDATED_EVENT = "log:updated";

/** Tauri listen 的签名别名：事件名 + 回调。 */
type TauriListen = <T>(event: string, handler: (event: { payload: T }) => void) => Promise<Unlisten>;

/** 惰性缓存的 listen 实现，避免 node 单测 / 浏览器预览环境顶层崩掉。 */
let cachedListen: TauriListen | undefined;

/**
 * 惰性取得 Tauri listen。
 *
 * 与 commands.ts 同样的原因：`@tauri-apps/api/event` 在非 Tauri 环境里
 * 静态导入会直接抛错，因此在真正订阅时才动态加载。
 */
async function resolveListen(): Promise<TauriListen> {
  if (cachedListen !== undefined) return cachedListen;
  const mod = (await import("@tauri-apps/api/event")) as { listen?: TauriListen };
  if (typeof mod.listen !== "function") {
    throw new Error("Tauri runtime 不可用：@tauri-apps/api/event 未导出 listen");
  }
  cachedListen = mod.listen;
  return cachedListen;
}

/**
 * 订阅会话域事件。
 *
 * @param handler 收到事件时回调，payload 由 Rust 侧的 `DomainEvent` 序列化而来
 * @returns 取消订阅函数
 */
export async function onAgentEvent<T = unknown>(handler: (payload: T) => void): Promise<Unlisten> {
  const listen = await resolveListen();
  return listen<T>(AGENT_EVENT, (event) => handler(event.payload));
}

/**
 * 订阅 AI 流式 token。
 *
 * @param handler 收到一个 token 片段时回调
 * @returns 取消订阅函数
 */
export async function onAiToken<T = unknown>(handler: (payload: T) => void): Promise<Unlisten> {
  const listen = await resolveListen();
  return listen<T>(AI_TOKEN_EVENT, (event) => handler(event.payload));
}

/**
 * 订阅远程会话全量快照推送（`remote:sessions`）。
 *
 * @param handler 收到最新快照数组时回调
 * @returns 取消订阅函数
 */
export async function onRemoteSessions<T = unknown>(handler: (payload: T) => void): Promise<Unlisten> {
  const listen = await resolveListen();
  return listen<T>(REMOTE_SESSIONS_EVENT, (event) => handler(event.payload));
}

/** 运行日志写入/滚动推送载荷。 */
export interface LogUpdatedPayload {
  /** 刚刚写入的日志文件名；空串表示高频合并后的全量刷新提示 */
  fileName: string;
  /** 是否发生了滚动换新文件（需刷新文件列表） */
  rolled: boolean;
}

/**
 * 订阅运行日志写入与滚动通知（`log:updated`）。
 *
 * @param handler 收到写入/滚动信号时回调
 * @returns 取消订阅函数
 */
export async function onLogUpdated(handler: (payload: LogUpdatedPayload) => void): Promise<Unlisten> {
  const listen = await resolveListen();
  return listen<LogUpdatedPayload>(LOG_UPDATED_EVENT, (event) => handler(event.payload));
}
