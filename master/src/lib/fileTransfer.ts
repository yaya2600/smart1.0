//! 文件传输页的纯逻辑层：远端路径工具、回执判定与事件等待。
//!
//! 为什么单独成模块：文件传输涉及两类完全不同的回执语义——
//! - 上传完成是 `Type=Info` 且 `message="Uploaded file: ..."`，`output` 为空；
//! - 下载完成是 `Type=Good` 且 `message="Finished download of file: ..."`。
//! 复用交互终端的输出等待函数会把这些「只有 message 的结果」当成空输出，
//! 一直等到超时。因此这里按传输方向写独立的判定与等待函数，
//! 同时检查 `message` 与 `output`，避免误判。
//!
//! v2 单进程版的数据面：等待回执不再轮询 REST，而是订阅 `agent:event`
//! 推送的事件源。本模块只依赖注入的 `TransferEventSource` 接口，
//! 被 node 单元测试直接导入时不会触碰 Tauri / window。

import type { TransferDirection } from "../pages/files/types.ts";

// 历史记录的形状与读写实现放在 `pages/files/transferHistory.ts`；
// 这里原样转出，保持既有导入路径可用。
export {
  TRANSFER_HISTORY_KEY,
  TRANSFER_HISTORY_LIMIT,
  appendTransferRecord,
  clearTransferHistory,
  loadTransferHistory,
  parseTransferHistory,
  saveTransferHistory,
} from "../pages/files/transferHistory.ts";
export type {
  TransferHistoryStorage,
  TransferRecord,
} from "../pages/files/transferHistory.ts";
export type { TransferDirection, TransferStatus } from "../pages/files/types.ts";

/** 传输等待上限，单位毫秒。文件可能较大，给 2 分钟；超时明确报错。 */
export const TRANSFER_TIMEOUT_MS = 120_000;

/** 毫秒与秒的换算基数，仅用于错误文案。 */
const MS_PER_SECOND = 1000;

/** 等待事件期间的单次休眠切片，单位毫秒；越小越灵敏，但会空转。 */
const EVENT_WAIT_SLICE_MS = 50;

/**
 * 按目标操作系统选择远端初始目录。
 *
 * Windows 从盘符根开始，其余平台从 POSIX 根开始；两者都是 agent 一定能
 * 解析的绝对路径，不依赖 agent 当前工作目录。
 */
export function defaultRemotePath(os: string): string {
  return /windows/i.test(os) ? "C:\\" : "/";
}

/** 取远端路径的最后一段，兼容 Windows 反斜杠与 POSIX 斜杠。 */
export function remoteBasename(path: string): string {
  const trimmed = path.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  const index = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
  return index < 0 ? trimmed : trimmed.slice(index + 1);
}

/**
 * agent 回执的最小形状。
 *
 * 为什么不用 `AgentOutputEntry`：v2 的 `agent:event` 由 Rust 侧事件桥把 `OperatorMessage`
 * 整理后发出；`AgentResponse` 拍平成 `task_id` / `response_type` / `message` / `output`，
 * 其余消息保留 `{ Head, Body }` 信封。这里只声明判定真正会读到的字段，
 * 其余字段一律忽略。字段全部可选，缺省按空串处理。
 */
export interface TransferEntryLike {
  /** 数据库行号；事件推送里可能没有。 */
  id?: number;
  /** 任务 id；判定按它过滤。 */
  task_id?: string;
  /** 响应类型标签（INFO / GOOD / ERROR / EXIT 等）。 */
  response_type?: string;
  /** 人类可读状态文本。 */
  message?: string;
  /** agent 原始输出。 */
  output?: string;
}

/** 把任意对象归一化成一条回执；缺少任务 id 时返回 null。 */
function normalizeTransferEntry(source: Record<string, unknown>): TransferEntryLike | null {
  const rawTaskId = source.task_id ?? source.taskId;
  if (typeof rawTaskId !== "string" && typeof rawTaskId !== "number") return null;
  const taskId = String(rawTaskId);
  if (!taskId) return null;
  const responseType = source.response_type ?? source.responseType;
  const message = source.message;
  const output = source.output;
  const id = source.id;
  return {
    id: typeof id === "number" && Number.isFinite(id) ? id : undefined,
    task_id: taskId,
    response_type: typeof responseType === "string" ? responseType : "",
    message: typeof message === "string" ? message : "",
    output: typeof output === "string" ? output : "",
  };
}

/** 容器字段的尝试顺序：不同事件包装层用不同键名。 */
const EVENT_CONTAINER_KEYS = ["entries", "payload", "event", "data"] as const;

/**
 * 从任意事件 payload 中提取回执条目。
 *
 * `agent:event` 的载荷有两种：`AgentResponse` 拍平后的回执对象，
 * 以及其它消息的 `{ Head, Body }` 信封；也可能出现它们的数组。
 * 这里逐层拆包并把数组摊平，遇到不认识的结构返回空数组而不是抛错，
 * 保证事件流里混入无关事件时不会打断传输等待。
 */
export function extractEventEntries(payload: unknown): TransferEntryLike[] {
  if (payload === null || payload === undefined) return [];
  if (Array.isArray(payload)) return payload.flatMap((item) => extractEventEntries(item));
  if (typeof payload !== "object") return [];

  const record = payload as Record<string, unknown>;
  // 形状 1：本身就是一条回执。
  if (
    "response_type" in record ||
    "responseType" in record ||
    "task_id" in record ||
    "taskId" in record
  ) {
    const entry = normalizeTransferEntry(record);
    if (entry !== null) return [entry];
  }
  // 形状 2：包装层，递归拆开第一个能产出条目的容器。
  for (const key of EVENT_CONTAINER_KEYS) {
    const nested = record[key];
    if (nested === undefined) continue;
    const entries = extractEventEntries(nested);
    if (entries.length > 0) return entries;
  }
  return [];
}

/** 一条回执的判定结果；null 表示与本次传输无关，继续等待。 */
export type TransferVerdict =
  | { state: "success"; message: string }
  | { state: "failed"; message: string }
  | { state: "pending"; message: string }
  | null;

/** 合并 message 与 output：不同 agent 家族把结果放在不同字段。 */
function entryText(entry: TransferEntryLike): string {
  const message = (entry.message ?? "").trim();
  const output = (entry.output ?? "").trim();
  if (message && output) return `${message}\n${output}`;
  return message || output;
}

/** 错误回执的可读原因：优先 output，其次 message，最后给兜底文案。 */
function entryErrorText(entry: TransferEntryLike): string {
  return (entry.output ?? "").trim() || (entry.message ?? "").trim() || "agent 返回错误";
}

/**
 * 判定一条 agent 回执对本次传输意味着什么。
 *
 * @param entry 输出条目
 * @param direction 传输方向
 * @returns success / failed / pending；与传输无关时返回 null
 */
export function classifyTransferEntry(
  entry: TransferEntryLike,
  direction: TransferDirection,
): TransferVerdict {
  const type = (entry.response_type ?? "").toUpperCase();
  if (type.includes("ERROR") || type.includes("EXIT")) {
    return { state: "failed", message: entryErrorText(entry) };
  }
  const text = entryText(entry);
  if (direction === "upload") {
    if (text.includes("Uploaded file:")) {
      return { state: "success", message: text };
    }
    return null;
  }

  // 顺序不能反：完成文案本身也包含 `download of file:`。
  if (text.includes("Finished download of file:")) {
    return { state: "success", message: text };
  }
  if (text.includes("download of file:")) {
    return { state: "pending", message: text };
  }
  return null;
}

/** 取消订阅函数；与 `lib/events.ts` 的 Unlisten 形状一致，但不静态依赖它。 */
export type TransferUnlisten = () => void;

/** 事件源：生产环境由 `onAgentEvent` 包装，测试里用假实现。 */
export interface TransferEventSource {
  /** 订阅回调；允许同步返回退订函数，也允许返回 Promise。 */
  subscribe(handler: (payload: unknown) => void): Promise<TransferUnlisten> | TransferUnlisten;
}

/** 传输层注入点：生产环境包 `agentUpload` / `agentDownload`。 */
export interface TransferTransport {
  /** 上传一个文件；返回底层命令的原始结果。 */
  upload(params: {
    agentId: string;
    remotePath: string;
    contentBase64: string;
  }): Promise<unknown>;
  /** 下载一个文件；返回底层命令的原始结果。 */
  download(params: { agentId: string; remotePath: string }): Promise<unknown>;
}

/** 等待传输回执的可调参数；测试通过 now/sleep 注入假时钟。 */
export interface AwaitTransferOptions {
  /** 超时毫秒数，默认 `TRANSFER_TIMEOUT_MS`。 */
  timeoutMs?: number;
  /** 当前时间函数，默认 `Date.now`。 */
  now?: () => number;
  /** 休眠函数，默认 `setTimeout`。 */
  sleep?: (ms: number) => Promise<void>;
}

/** 等待结果：匹配到的条目与最终成功文案。 */
export interface TransferOutcome {
  /** 本次任务匹配到的全部回执条目（含进行中的进度条目）。 */
  entries: TransferEntryLike[];
  /** 成功回执的原始文本。 */
  message: string;
}

/** 传输等待超时：与普通错误区分，界面据此给出「agent 未响应」解释。 */
export class TransferTimeoutError extends Error {
  /** 本次等待的超时毫秒数，供文案换算。 */
  readonly timeoutMs: number;

  constructor(timeoutMs: number) {
    super(
      `等待 ${timeoutMs / MS_PER_SECOND} 秒仍未收到 agent 的传输回执。会话可能处于休眠，或当前 agent 未实现文件上传/下载。`,
    );
    this.name = "TransferTimeoutError";
    this.timeoutMs = timeoutMs;
  }
}

/** 默认休眠实现：把 setTimeout 包成 Promise。 */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * 订阅事件流，直到本次任务出现成功/失败回执或超时。
 *
 * 关键约束：
 * - 只收集 `task_id` 完全匹配的条目；
 * - 同时检查 `message` 与 `output`，因为上传/下载完成事件没有 output；
 * - 下载进度（Info）不当作完成，继续等待 Finished；
 * - 超时抛 `TransferTimeoutError`，由界面显示「agent 未响应」。
 */
export async function awaitTransferWith(
  source: TransferEventSource,
  taskId: string,
  direction: TransferDirection,
  options: AwaitTransferOptions = {},
): Promise<TransferOutcome> {
  const timeoutMs = options.timeoutMs ?? TRANSFER_TIMEOUT_MS;
  const now = options.now ?? Date.now;
  const sleep = options.sleep ?? defaultSleep;
  const deadline = now() + timeoutMs;

  const matched: TransferEntryLike[] = [];
  let successMessage: string | null = null;
  let failure: Error | null = null;
  let finished = false;

  /** 事件回调：只认本次任务，命中终态后停止继续收集。 */
  const handle = (payload: unknown): void => {
    if (finished) return;
    for (const entry of extractEventEntries(payload)) {
      if ((entry.task_id ?? "") !== taskId) continue;
      matched.push(entry);
      const verdict = classifyTransferEntry(entry, direction);
      if (verdict?.state === "success") {
        successMessage = verdict.message;
        finished = true;
        return;
      }
      if (verdict?.state === "failed") {
        failure = new Error(verdict.message);
        finished = true;
        return;
      }
    }
  };

  // 先订阅再进入等待循环：事件可能在订阅返回前就到达。
  const subscribed = source.subscribe(handle);
  let unsubscribe: TransferUnlisten | null = null;
  try {
    unsubscribe = typeof subscribed === "function" ? subscribed : await subscribed;
    while (!finished) {
      if (now() >= deadline) throw new TransferTimeoutError(timeoutMs);
      await sleep(EVENT_WAIT_SLICE_MS);
    }
  } finally {
    unsubscribe?.();
  }

  if (failure !== null) throw failure;
  return { entries: matched, message: successMessage ?? "" };
}

/** 把传输错误翻译成界面文案：超时单独解释，其余直接取错误消息。 */
export function describeTransferError(error: unknown): string {
  if (error instanceof TransferTimeoutError) return error.message;
  if (error instanceof Error) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  return "文件传输失败";
}
