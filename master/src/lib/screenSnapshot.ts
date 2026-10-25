//! 2510 单张截图的 loot 轮询与格式判定。
//!
//! 截图任务本身是异步的：master 下发 2510 后，teamserver 要等 Agent 回传
//! 才会写入 loot。这里把「从 loot 列表里挑出本次新增的那一条」抽成纯函数，
//! 便于在 node 环境单测轮询语义，不必启动 Tauri 或 teamserver。

/** 截图轮询间隔，单位毫秒。1 秒足够快，也不会把 REST 接口打爆。 */
export const SNAPSHOT_POLL_INTERVAL_MS = 1000;

/** 单张截图的总等待上限，单位毫秒。Archon 的 GDI 截图通常在 1 秒内返回。 */
export const SNAPSHOT_TIMEOUT_MS = 60_000;

/** loot 列表项的最小字段；服务端 LootSummary 的其余字段这里用不到。 */
export interface LootListItem {
  /** 服务端自增 id，越大越新。 */
  id: number;
  /** 原始文件名，例如 `Desktop_25.10.2026-12.00.00.bmp`。 */
  name: string;
}

/** 截图预览状态：blob URL 由调用方负责在替换/卸载时 revoke。 */
export interface SnapshotState {
  /** loot id，用于下载原图。 */
  id: number;
  /** 服务端文件名，下载时作为落盘名。 */
  name: string;
  /** `URL.createObjectURL` 生成的本地预览地址。 */
  url: string;
}

/**
 * 从 loot 列表里挑出比基线更新的最新一条。
 *
 * @param items 服务端返回的列表（不保证顺序）
 * @param baselineId 下发任务前看到的最大 id；0 表示此前没有截图
 * @returns 新增项中 id 最大的一条；没有新增时返回 null
 */
export function pickNewestNewLoot(
  items: readonly LootListItem[],
  baselineId: number,
): LootListItem | null {
  let newest: LootListItem | null = null;
  for (const item of items) {
    if (item.id <= baselineId) continue;
    if (newest === null || item.id > newest.id) newest = item;
  }
  return newest;
}

/**
 * 按 base64 前缀判断图片 MIME。
 *
 * PNG base64 以 `iVBORw0KGgo` 开头（对应 `89 50 4E 47 0D 0A 1A 0A`）；
 * BMP 以 `Qk` 开头（对应 ASCII "BM"）。未知格式交给浏览器按二进制处理，
 * 避免把损坏数据误标成图片。
 */
export function imageMimeFromBase64(base64: string): string {
  if (base64.startsWith("iVBORw0KGgo")) return "image/png";
  if (base64.startsWith("Qk")) return "image/bmp";
  return "application/octet-stream";
}
