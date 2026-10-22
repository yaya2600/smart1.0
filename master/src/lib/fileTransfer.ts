//! 文件传输页的纯逻辑层：历史记录、远端路径工具、回执判定与等待。
//!
//! 为什么单独成模块：文件传输涉及两类完全不同的回执语义——
//! - 上传完成是 `Type=Info` 且 `message="Uploaded file: ..."`，`output` 为空；
//! - 下载完成是 `Type=Good` 且 `message="Finished download of file: ..."`。
//! 复用交互终端的 `awaitTaskOutputWith` 会把这些「只有 message 的结果」当成
//! 空输出，一直轮询到超时。因此这里按传输方向写独立的判定与等待函数，
//! 同时检查 `message` 与 `output`，避免误判。
//!
//! 本模块被 node 单元测试直接导入，禁止静态依赖 apiClient（会触碰 Tauri/window）。
import { fetchAgentOutputWith, type AgentGateway } from "./agentApi.ts";
import type { AgentOutputEntry } from "./agentTypes.ts";
import { AgentTaskTimeoutError, describeAgentTaskError } from "./sessionActions.ts";

/** 传输方向：上传=本地→远端，下载=远端→本地。 */
export type TransferDirection = "upload" | "download";

/** 传输结果：只保留成功与失败两种终态，进行中不落历史。 */
export type TransferStatus = "success" | "failed";

/** 历史记录最多保留条数：超出后丢弃最旧的记录，避免 localStorage 无限增长。 */
export const TRANSFER_HISTORY_LIMIT = 200;

/** localStorage 键名：与连接配置的 `smartlink.*` 前缀保持一致。 */
export const TRANSFER_HISTORY_KEY = "smartlink.transfer.history";

/** 传输等待上限，单位毫秒。文件可能较大，给 2 分钟；超时明确报错。 */
export const TRANSFER_TIMEOUT_MS = 120_000;

/** 传输回执轮询间隔，单位毫秒。比终端稍快，避免大文件完成后界面滞后。 */
export const TRANSFER_POLL_INTERVAL_MS = 1_000;

/** 毫秒与秒的换算基数，仅用于错误文案。 */
const MS_PER_SECOND = 1000;

/** 一条传输历史。字段全部为界面直接可展示的最终值。 */
export interface TransferRecord {
  /** 唯一 id，用于 React key 与去重；由调用方生成。 */
  id: string;
  /** 发生时刻（Unix 毫秒）。 */
  at: number;
  /** 传输方向。 */
  direction: TransferDirection;
  /** 本地文件绝对路径；上传时为源文件，下载时为目标文件（失败时可能为空串）。 */
  localPath: string;
  /** 远端文件绝对路径。 */
  remotePath: string;
  /** 文件字节数；未知时为 null。 */
  sizeBytes: number | null;
  /** 终态：成功或失败。 */
  status: TransferStatus;
  /** 失败原因；成功时为 null。 */
  error: string | null;
  /** 目标 agent id，8 位十六进制。 */
  agentId: string;
}

/** 可注入的存储接口：单元测试用内存实现，生产环境用 localStorage。 */
export interface TransferHistoryStorage {
  /** 读取原始 JSON 文本；不存在返回 null。 */
  getItem(key: string): string | null;
  /** 写入 JSON 文本。 */
  setItem(key: string, value: string): void;
  /** 删除键，用于「清空历史」。 */
  removeItem(key: string): void;
}

/** 默认存储：localStorage 不可用（隐私模式/非浏览器）时返回 null。 */
function defaultStorage(): TransferHistoryStorage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

/** 判断一个未知值是否是合法的传输方向。 */
function isDirection(value: unknown): value is TransferDirection {
  return value === "upload" || value === "download";
}

/** 判断一个未知值是否是合法的终态。 */
function isStatus(value: unknown): value is TransferStatus {
  return value === "success" || value === "failed";
}

/** 从 JSON 值里读取字符串字段；类型不符时返回 null。 */
function readString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/**
 * 解析历史 JSON。
 *
 * 容错策略：单条记录字段不合法就丢弃该条，不让一条脏数据清空整个历史。
 * 返回值按存储顺序（新在前）并裁剪到上限。
 */
export function parseTransferHistory(raw: string | null): TransferRecord[] {
  if (raw === null || !raw.trim()) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(parsed)) return [];

  const records: TransferRecord[] = [];
  for (const item of parsed) {
    if (typeof item !== "object" || item === null) continue;
    const source = item as Record<string, unknown>;
    const id = readString(source.id);
    const at = typeof source.at === "number" && Number.isFinite(source.at) ? source.at : null;
    const direction = source.direction;
    const status = source.status;
    const localPath = readString(source.localPath);
    const remotePath = readString(source.remotePath);
    const agentId = readString(source.agentId);
    if (
      id === null ||
      at === null ||
      !isDirection(direction) ||
      !isStatus(status) ||
      localPath === null ||
      remotePath === null ||
      agentId === null
    ) {
      continue;
    }
    const sizeBytes =
      typeof source.sizeBytes === "number" && Number.isFinite(source.sizeBytes)
        ? source.sizeBytes
        : null;
    const error = readString(source.error);
    records.push({
      id,
      at,
      direction,
      localPath,
      remotePath,
      sizeBytes,
      status,
      error,
      agentId,
    });
  }
  return records.slice(0, TRANSFER_HISTORY_LIMIT);
}

/** 新记录插到最前面；同 id 去重；裁剪到上限。 */
export function appendTransferRecord(
  records: TransferRecord[],
  record: TransferRecord,
): TransferRecord[] {
  return [record, ...records.filter((item) => item.id !== record.id)].slice(
    0,
    TRANSFER_HISTORY_LIMIT,
  );
}

/** 读取历史；存储不可用或内容损坏时返回空数组。 */
export function loadTransferHistory(
  storage: TransferHistoryStorage | null = defaultStorage(),
): TransferRecord[] {
  if (storage === null) return [];
  try {
    return parseTransferHistory(storage.getItem(TRANSFER_HISTORY_KEY));
  } catch {
    return [];
  }
}

/** 保存历史；存储不可用时静默降级，不影响本次会话。 */
export function saveTransferHistory(
  records: TransferRecord[],
  storage: TransferHistoryStorage | null = defaultStorage(),
): void {
  if (storage === null) return;
  try {
    storage.setItem(TRANSFER_HISTORY_KEY, JSON.stringify(records));
  } catch {
    // 隐私模式或配额不足：历史只保留在内存中
  }
}

/** 清空历史；存储不可用时静默忽略。 */
export function clearTransferHistory(
  storage: TransferHistoryStorage | null = defaultStorage(),
): void {
  if (storage === null) return;
  try {
    storage.removeItem(TRANSFER_HISTORY_KEY);
  } catch {
    // 忽略删除失败
  }
}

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
 * 去掉 Windows 扩展长度前缀，统一远端路径比较口径。
 *
 * teamserver 保存 loot 时使用 agent 回报的规范化路径，常见形态是
 * `\\?\C:\dir\file`；界面上用户输入的是 `C:\dir\file`。两者指向同一文件，
 * 直接比较会导致下载完成后找不到 loot。这里同时兼容 `\\?\UNC\server\share`
 * 与设备前缀 `\\.\`，但只对 Windows 风格路径生效。
 */
function stripWindowsExtendedPrefix(path: string): string {
  if (path.startsWith("\\\\?\\UNC\\")) return `\\\\${path.slice("\\\\?\\UNC\\".length)}`;
  if (path.startsWith("\\\\?\\") || path.startsWith("\\\\.\\")) return path.slice(4);
  return path;
}

/** 远端路径比较口径：Windows 路径大小写不敏感、分隔符等价、忽略扩展长度前缀。 */
function comparableRemotePath(path: string): string {
  const trimmed = stripWindowsExtendedPrefix(path.trim());
  const looksWindows = /^[A-Za-z]:/.test(trimmed) || trimmed.includes("\\");
  if (!looksWindows) return trimmed;
  return trimmed.replace(/\//g, "\\").toLowerCase();
}

/**
 * 从 loot 列表里挑选与本次下载远端路径完全匹配的记录。
 *
 * 为什么必须精确匹配：teamserver 的 `file_path` 过滤是子串匹配，
 * 直接取第一条会把 `a.txt.bak` 误当成 `a.txt`。这里只接受规范化后相等的路径，
 * 并保留服务端「新在前」的顺序。
 */
export function selectLootForRemote(items: LootItem[], remotePath: string): LootItem | null {
  const target = comparableRemotePath(remotePath);
  for (const item of items) {
    if (item.file_path === null) continue;
    if (comparableRemotePath(item.file_path) === target) return item;
  }
  return null;
}

/** loot 列表接口的单条记录（字段与 teamserver LootSummary 一致）。 */
export interface LootItem {
  /** 数据库主键，下载走 `/api/v1/loot/{id}`。 */
  id: number;
  /** agent id，8 位大写十六进制。 */
  agent_id: string;
  /** 记录类型，下载文件固定为 `download`。 */
  kind: string;
  /** 文件名（远端路径 basename）。 */
  name: string;
  /** 远端原始路径；可能为 null。 */
  file_path: string | null;
  /** 文件字节数；可能为 null。 */
  size_bytes: number | null;
  /** 捕获时间（RFC 3339）。 */
  captured_at: string;
  /** 是否保存了文件内容。 */
  has_data: boolean;
  /** 触发该记录的操作员；可能为 null。 */
  operator: string | null;
  /** 触发该记录的命令行；可能为 null。 */
  command_line: string | null;
  /** 关联任务 id；可能为 null。 */
  task_id: string | null;
  /** 附加元数据；结构由服务端决定。 */
  metadata: unknown;
}

/** loot 列表分页响应。 */
export interface LootPage {
  /** 满足条件的总条数。 */
  total: number;
  /** 本次请求的 limit。 */
  limit: number;
  /** 本次请求的 offset。 */
  offset: number;
  /** 记录列表，按 id 倒序（新在前）。 */
  items: LootItem[];
}

/** 一条回执的判定结果；null 表示与本次传输无关，继续等待。 */
export type TransferVerdict =
  | { state: "success"; message: string }
  | { state: "failed"; message: string }
  | { state: "pending"; message: string }
  | null;

/** 合并 message 与 output：不同 agent 家族把结果放在不同字段。 */
function entryText(entry: AgentOutputEntry): string {
  const message = entry.message.trim();
  const output = entry.output.trim();
  if (message && output) return `${message}\n${output}`;
  return message || output;
}

/** 错误回执的可读原因：优先 output，其次 message，最后给兜底文案。 */
function entryErrorText(entry: AgentOutputEntry): string {
  return entry.output.trim() || entry.message.trim() || "agent 返回错误";
}

/**
 * 判定一条 agent 回执对本次传输意味着什么。
 *
 * @param entry 输出条目
 * @param direction 传输方向
 * @returns success / failed / pending；与传输无关时返回 null
 */
export function classifyTransferEntry(
  entry: AgentOutputEntry,
  direction: TransferDirection,
): TransferVerdict {
  const type = entry.response_type.toUpperCase();
  if (type.includes("ERROR") || type.includes("EXIT")) {
    return { state: "failed", message: entryErrorText(entry) };
  }

  const text = entryText(entry);
  if (!text) return null;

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

/** 等待传输回执的可调参数；测试通过 now/sleep 注入假时钟。 */
export interface AwaitTransferOptions {
  /** 起始游标；建议下发任务前取当前最大行号，避免历史回执串入。 */
  since?: number;
  /** 超时毫秒数，默认 `TRANSFER_TIMEOUT_MS`。 */
  timeoutMs?: number;
  /** 轮询间隔毫秒数，默认 `TRANSFER_POLL_INTERVAL_MS`。 */
  pollIntervalMs?: number;
  /** 当前时间函数，默认 `Date.now`。 */
  now?: () => number;
  /** 等待函数，默认 `setTimeout`。 */
  sleep?: (ms: number) => Promise<void>;
}

/** 等待结果：匹配到的条目与最终成功文案。 */
export interface TransferOutcome {
  /** 本次任务匹配到的全部回执条目。 */
  entries: AgentOutputEntry[];
  /** 成功回执的原始文本。 */
  message: string;
}

/** 默认等待实现：把 setTimeout 包成 Promise。 */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * 轮询输出，直到本次任务出现成功/失败回执或超时。
 *
 * 关键约束：
 * - 只收集 `task_id` 完全匹配的条目；
 * - 同时检查 `message` 与 `output`，因为上传/下载完成事件没有 output；
 * - 下载进度（Info）不当作完成，继续等待 Finished；
 * - 超时抛 `AgentTaskTimeoutError`，由界面显示「agent 未响应」。
 */
export async function awaitTransferWith(
  gateway: AgentGateway,
  agentId: string,
  taskId: string,
  direction: TransferDirection,
  options: AwaitTransferOptions = {},
): Promise<TransferOutcome> {
  const timeoutMs = options.timeoutMs ?? TRANSFER_TIMEOUT_MS;
  const pollIntervalMs = options.pollIntervalMs ?? TRANSFER_POLL_INTERVAL_MS;
  const now = options.now ?? Date.now;
  const sleep = options.sleep ?? defaultSleep;
  const deadline = now() + timeoutMs;

  let cursor = options.since;
  const matched: AgentOutputEntry[] = [];

  while (true) {
    const page = await fetchAgentOutputWith(gateway, agentId, cursor);
    for (const entry of page.entries) {
      if (entry.id > (cursor ?? -1)) cursor = entry.id;
      if (entry.task_id !== taskId) continue;
      matched.push(entry);
      const verdict = classifyTransferEntry(entry, direction);
      if (verdict?.state === "success") {
        return { entries: matched, message: verdict.message };
      }
      if (verdict?.state === "failed") {
        throw new Error(verdict.message);
      }
    }

    if (now() >= deadline) {
      throw new AgentTaskTimeoutError(timeoutMs);
    }
    await sleep(pollIntervalMs);
  }
}

/** 把传输错误翻译成界面文案：超时单独解释，其余走统一 HTTP 错误翻译。 */
export function describeTransferError(error: unknown): string {
  if (error instanceof AgentTaskTimeoutError) {
    return `等待 ${error.timeoutMs / MS_PER_SECOND} 秒仍未收到 agent 的传输回执。会话可能处于休眠，或当前 agent 未实现文件上传/下载。`;
  }
  return describeAgentTaskError(error);
}
