//! 传输进度事件的归一化：把 `agent:event` 的任意包装层压成进度展示字段。
//!
//! 为什么单独成模块：事件 payload 形状在 Rust 侧尚未冻结，
//! 归一化逻辑必须能被单元测试直接覆盖，而不是埋在 hook 里。

import type { TransferProgress } from "./types.ts";

/** 进度事件递归查找的最大深度：再深的包装层一律放弃，避免遍历大对象。 */
const PROGRESS_SEARCH_DEPTH = 4;

/** 进度百分比上限，防止异常事件把进度条画到容器外。 */
const MAX_PERCENT = 100;

/**
 * 已接收字节数的候选键名。
 *
 * 前四个是本地约定的 camelCase / snake_case；`CurrentSize` 是 Demon 传输
 * 协议的原始字段名（见 `core/src/dispatch/filesystem/download.rs` 的进度
 * 事件），Rust 侧以字符串数字写入，`readNumber` 负责归一。
 */
const RECEIVED_KEYS = [
  "receivedBytes",
  "received_bytes",
  "transferredBytes",
  "transferred_bytes",
  "CurrentSize",
] as const;

/**
 * 总字节数的候选键名。
 *
 * `ExpectedSize` 是进度事件的协议字段，`SizeBytes` 只出现在完成事件里；
 * 两者都能让进度条在最后一条事件上落到 100%。
 */
const TOTAL_KEYS = [
  "totalBytes",
  "total_bytes",
  "sizeBytes",
  "size_bytes",
  "ExpectedSize",
  "SizeBytes",
] as const;

/** 显式百分比的候选键名：有就优先于自行计算。 */
const PERCENT_KEYS = ["percent", "progress"] as const;

/** 文件名字段的候选键名；`FileName` 是下载进度事件的协议字段。 */
const LABEL_KEYS = ["fileName", "file_name", "FileName", "label", "name"] as const;

/**
 * 从任意对象里读第一个有限数字字段；没有时返回 null。
 *
 * 同时接受数字与「纯数字字符串」：协议侧的 `CurrentSize` / `ExpectedSize`
 * 以 JSON 字符串下发（避免 64 位整数在 JS 侧丢精度），只认 number 会让
 * 进度条永远停在 0。空串、空白串与非数字文本一律视为缺失。
 */
export function readNumber(source: Record<string, unknown>, keys: readonly string[]): number | null {
  for (const key of keys) {
    const value = source[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
    if (typeof value === "string" && value.trim() !== "") {
      const parsed = Number(value);
      if (Number.isFinite(parsed)) return parsed;
    }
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
