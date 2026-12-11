//! 传输层的生产实现：把 `lib/commands.ts` 与 `lib/events.ts` 适配成注入接口。
//!
//! 为什么单独一层：`lib/fileTransfer.ts` 只认 `TransferTransport` /
//! `TransferEventSource` 两个接口，测试用假实现即可；只有本文件静态依赖
//! Tauri 命令与事件桥，node 单测不会因为 import 而崩。

import { agentDownload, agentUploadFile } from "../../lib/commands.ts";
import { onAgentEvent } from "../../lib/events.ts";
import type { TransferEventSource, TransferTransport, TransferUnlisten } from "../../lib/fileTransfer.ts";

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
 * 生产传输层：上传/下载只下发路径命令，文件字节全程留在 Rust 进程内（零 Base64）。
 */
export const agentTransport: TransferTransport = {
  /** 上传：把本地与远端路径交给 Rust 进程内直接读盘入队。 */
  upload(params) {
    return agentUploadFile<unknown>({
      agentId: params.agentId,
      localPath: params.localPath,
      remotePath: params.remotePath,
    });
  },
  /** 下载：只给远端路径，内容落进 loot 后由 Rust 直接落盘到目标目录。 */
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
