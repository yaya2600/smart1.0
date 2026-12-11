//! 下载落地：完成事件只带任务 id，文件正文要从 loot 表按 `task_id` 找回。
//!
//! 为什么单独成模块：v2 的 `agent_download` 只返回任务 id（正文由 core 落进
//! `ts_loot`），下载完成后必须在 loot 里按 `metadata.task_id` 找那条记录，
//! 再由 Rust 侧进程内直落盘。匹配与轮询是纯逻辑，放在这里才能用 node 单测覆盖，
//! 不必启动 Tauri、也不必真的 sleep。

/** loot 列表项的最小字段；`summarize` 的其余字段这里用不到。 */
export interface DownloadLootItem {
  /** 服务端自增 id，取正文时按它查。 */
  id: number;
  /** 归一后的传输任务 id，与 `agent_download` 返回值一致。 */
  taskId: string;
  /** 文件字节数；旧记录或异常写入可能为 null。 */
  sizeBytes: number | null;
}

/** loot 可能比完成事件晚一拍落库；6 次 × 200 ms 覆盖单机常见延迟。 */
export const LOOT_POLL_ATTEMPTS = 6;

/** 轮询间隔（毫秒）；只在本进程内等待，不产生远程请求压力。 */
export const LOOT_POLL_INTERVAL_MS = 200;

/** 把任意值收成对象；数组、null、原始值一律返回 null。 */
function asRecord(value: unknown): Record<string, unknown> | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

/** 任务 id 归一：字符串原样 trim，数字转文本；缺失返回空串。 */
function taskIdOf(value: unknown): string {
  if (typeof value === "string") return value.trim();
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return "";
}

/**
 * 从 `loot.list` 返回值里挑出与任务 id 匹配的一条。
 *
 * 接受两种形状：`{ items: [...] }`（v2 dispatch 的分页回执）与裸数组。
 * 同一任务的重试记录可能不止一条，这里取列表里第一条命中项；core 按 id
 * 倒序返回，也就是最新的一条，与用户刚下载的文件一致。
 */
export function pickLootForTask(items: unknown, taskId: string): DownloadLootItem | null {
  const wanted = taskId.trim();
  if (wanted === "") return null;
  const list = Array.isArray(items) ? items : asRecord(items)?.items;
  if (!Array.isArray(list)) return null;
  for (const item of list) {
    const record = asRecord(item);
    if (record === null) continue;
    const id = record.id;
    if (typeof id !== "number" || !Number.isFinite(id)) continue;
    const recordTaskId = taskIdOf(record.task_id ?? record.taskId ?? record.TaskID);
    if (recordTaskId !== wanted) continue;
    const rawSize = record.size_bytes ?? record.sizeBytes;
    const sizeBytes = typeof rawSize === "number" && Number.isFinite(rawSize) ? rawSize : null;
    return { id, taskId: recordTaskId, sizeBytes };
  }
  return null;
}

/** 本进程内的等待；`delayMs <= 0` 时直接让出一次事件循环。 */
function sleep(delayMs: number): Promise<void> {
  if (delayMs <= 0) return Promise.resolve();
  return new Promise((resolve) => {
    setTimeout(resolve, delayMs);
  });
}

/**
 * 轮询 `loot.list` 直到命中任务 id；次数用尽仍没有则返回 null。
 *
 * `load` 由调用方注入（生产实现是 `lootList({ kind: "download", ... })`），
 * 单测传假函数即可验证次数与命中时机，不依赖 Tauri 命令。
 */
export async function waitForLootForTask(
  load: () => Promise<unknown>,
  taskId: string,
  attempts: number = LOOT_POLL_ATTEMPTS,
  delayMs: number = LOOT_POLL_INTERVAL_MS,
): Promise<DownloadLootItem | null> {
  const rounds = Math.max(1, Math.trunc(attempts));
  for (let attempt = 0; attempt < rounds; attempt += 1) {
    const found = pickLootForTask(await load(), taskId);
    if (found !== null) return found;
    if (attempt + 1 < rounds) await sleep(delayMs);
  }
  return null;
}
