//! 传输层的生产实现：把 `lib/commands.ts` 与 `lib/events.ts` 适配成注入接口。
//!
//! 为什么单独一层：`lib/fileTransfer.ts` 只认 `TransferTransport` /
//! `TransferEventSource` 两个接口，测试用假实现即可；只有本文件静态依赖
//! Tauri 命令与事件桥，node 单测不会因为 import 而崩。

import { agentDownload, agentUpload } from "../../lib/commands.ts";
import { onAgentEvent } from "../../lib/events.ts";
import type {
  TransferEventSource,
  TransferTransport,
  TransferUnlisten,
} from "../../lib/fileTransfer.ts";

/** 下载结果里可能承载 base64 文本的字段名，按优先级尝试。 */
const DOWNLOAD_CONTENT_KEYS = ["content", "data", "base64", "contentBase64"] as const;

/**
 * 生产事件源：订阅 `agent:event`，由等待函数自行过滤 task id。
 *
 * `onAgentEvent` 返回 Promise<Unlisten>，与 `TransferEventSource.subscribe`
 * 允许的「同步或异步退订函数」契约一致，直接转交即可。
 */
export const agentEventSource: TransferEventSource = {
  subscribe(handler: (payload: unknown) => void): Promise<TransferUnlisten> {
    return onAgentEvent<unknown>(handler);
  },
};

/**
 * 生产传输层：上传/下载只下发命令，结果等待交给 `awaitTransferWith`。
 *
 * 参数键名统一 camelCase，与 `lib/commands.ts` 的约定保持一致；
 * Rust 侧若仍用 snake_case，由命令层适配，界面不再感知。
 */
export const agentTransport: TransferTransport = {
  /** 上传：本地内容以 base64 文本随命令下发。 */
  upload(params) {
    return agentUpload<unknown>({
      agentId: params.agentId,
      remotePath: params.remotePath,
      contentBase64: params.contentBase64,
    });
  },
  /** 下载：只给远端路径，内容由 agent 回执或后续事件带回。 */
  download(params) {
    return agentDownload<unknown>({
      agentId: params.agentId,
      remotePath: params.remotePath,
    });
  },
};

/**
 * 从命令返回值里取任务 id。
 *
 * Rust 侧的字段命名尚未统一：可能是 camelCase、snake_case、协议原始名，
 * 也可能嵌在 `task` 对象里。这里按顺序尝试，全部不匹配时返回 null，
 * 由调用方提示「命令未返回任务 id」，而不是拿空字符串去等事件。
 */
export function extractTaskId(result: unknown): string | null {
  if (result === null || typeof result !== "object") return null;
  const record = result as Record<string, unknown>;
  for (const key of ["taskId", "task_id", "TaskID"]) {
    const value = record[key];
    if (typeof value === "string" && value.trim()) return value;
    if (typeof value === "number" && Number.isFinite(value)) return String(value);
  }
  const nested = record.task;
  if (nested !== null && typeof nested === "object") {
    const id = (nested as Record<string, unknown>).id;
    if (typeof id === "string" && id.trim()) return id;
    if (typeof id === "number" && Number.isFinite(id)) return String(id);
  }
  return null;
}

/**
 * 从下载返回值里取 base64 内容。
 *
 * 兼容三种形态：直接返回字符串、平铺字段、嵌套 `file.content`。
 * 取不到时返回 null，调用方据此报错，不把空文件写盘。
 */
export function extractDownloadBase64(result: unknown): string | null {
  if (typeof result === "string" && result) return result;
  if (result === null || typeof result !== "object") return null;
  const record = result as Record<string, unknown>;
  for (const key of DOWNLOAD_CONTENT_KEYS) {
    const value = record[key];
    if (typeof value === "string" && value) return value;
  }
  const file = record.file;
  if (file !== null && typeof file === "object") {
    const content = (file as Record<string, unknown>).content;
    if (typeof content === "string" && content) return content;
  }
  return null;
}