//! 传输进度事件的归一化：把 `agent:event` 的任意包装层压成进度展示字段。
//!
//! 为什么单独成模块：事件 payload 形状在 Rust 侧尚未冻结，
//! 归一化逻辑必须能被单元测试直接覆盖，而不是埋在 hook 里。

import type { TransferProgress } from "./types.ts";

/** 进度事件递归查找的最大深度：再深的包装层一律放弃，避免遍历大对象。 */
const PROGRESS_SEARCH_DEPTH = 4;

/** 进度百分比上限，防止异常事件把进度条画到容器外。 */
const MAX_PERCENT = 100;

/** 已接收字节数的候选键名：camelCase 与 snake_case 都可能出现。 */
const RECEIVED_KEYS = ["receivedBytes", "received_bytes", "transferredBytes", "transferred_bytes"] as const;

/** 总字节数的候选键名。 */
const TOTAL_KEYS = ["totalBytes", "total_bytes", "sizeBytes", "size_bytes"] as const;

/** 显式百分比的候选键名：有就优先于自行计算。 */
const PERCENT_KEYS = ["percent", "progress"] as const;

/** 文件名字段的候选键名。 */
const LABEL_KEYS = ["fileName", "file_name", "label", "name"] as const;

/** 从任意对象里读第一个有限数字字段；没有时返回 null。 */
export function readNumber(source: Record<string, unknown>, keys: readonly string[]): number | null {
  for (const key of keys) {
    const value = source[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
  }
  return null;
}

/** 把任务 id 归一成字符串；数字 id 也接受，与事件侧比较时统一成文本。 */
export function taskIdOf(source: Record<string, unknown>): string {
  const raw = source.taskId ?? source.task_id ?? source.TaskID;
  if (typeof raw === "string") return raw;
  if (typeof raw === "number" && Number.isFinite(raw)) return String(raw);
  return "";
}

/** 在事件 payload 里递归找与当前任务匹配的进度对象。 */
export function findProgressRecord(
  source: unknown,
  taskId: string,
  depth: number,
): Record<string, unknown> | null {
  if (depth > PROGRESS_SEARCH_DEPTH || source === null || typeof source !== "object") return null;
  if (Array.isArray(source)) {
    for (const item of source) {
      const found = findProgressRecord(item, taskId, depth + 1);
      if (found !== null) return found;
    }
    return null;
  }
  const record = source as Record<string, unknown>;
  const hasNumber = readNumber(record, RECEIVED_KEYS) !== null || readNumber(record, PERCENT_KEYS) !== null;
  if (taskIdOf(record) === taskId && hasNumber) return record;
  for (const value of Object.values(record)) {
    const found = findProgressRecord(value, taskId, depth + 1);
    if (found !== null) return found;
  }
  return null;
}

/** 把事件对象归一成进度展示字段；缺总量时按已接收展示。 */
export function toProgress(record: Record<string, unknown>): TransferProgress {
  const received = readNumber(record, RECEIVED_KEYS) ?? 0;
  const total = readNumber(record, TOTAL_KEYS) ?? 0;
  const explicit = readNumber(record, PERCENT_KEYS);
  // 没有显式百分比时按已接收 / 总量换算；总量未知则保持 0。
  const computed = total > 0 ? Math.round((received / total) * MAX_PERCENT) : 0;
  const percent = Math.max(0, Math.min(MAX_PERCENT, explicit ?? computed));
  // 按候选键取第一个字符串文件名；事件字段名未冻结，多写几种形态。
  const rawLabel = LABEL_KEYS.map((key) => record[key]).find((value) => typeof value === "string");
  return {
    percent,
    transferredBytes: received,
    totalBytes: total,
    label: typeof rawLabel === "string" ? rawLabel : "",
    failed: record.failed === true || typeof record.error === "string",
  };
}

/** 取本地 stat 的字节数；命令返回形状未定时用目录项大小兜底。 */
export function statSizeOf(value: unknown, fallback: number): number {
  if (value !== null && typeof value === "object") {
    const size = readNumber(value as Record<string, unknown>, ["size", "sizeBytes", "size_bytes"]);
    if (size !== null) return size;
  }
  return fallback;
}