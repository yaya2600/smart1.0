//! 传输历史的本地持久化层：只读写 localStorage，不碰网络与 Tauri。
//!
//! 为什么独立成模块：历史是纯数据，页面只关心「读到什么 / 写回什么」；
//! 把解析容错与配额降级收敛在这里，单元测试可以用内存存储直接验证。

import type { TransferDirection, TransferStatus } from "./types.ts";

/** 历史记录最多保留条数：超出后丢弃最旧的记录，避免 localStorage 无限增长。 */
export const TRANSFER_HISTORY_LIMIT = 200;

/** localStorage 键名：与连接配置的 `smartlink.*` 前缀保持一致。 */
export const TRANSFER_HISTORY_KEY = "smartlink.transfer.history";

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