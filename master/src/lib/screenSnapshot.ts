//! 2510 单张截图的 loot 轮询与格式判定。
//!
//! 截图任务本身是异步的：master 下发 2510 后，本机 Core 要等 Agent 回传
//! 才会写入 loot。这里把「从 loot 列表里挑出本次新增的那一条」抽成纯函数，
//! 便于在 node 环境单测轮询语义，不必启动 Tauri 或本机 Core。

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
export function pickNewestNewLoot(items: readonly LootListItem[], baselineId: number): LootListItem | null {
  let newest: LootListItem | null = null;
  for (const item of items) {
    if (item.id <= baselineId) continue;
    if (newest === null || item.id > newest.id) newest = item;
  }
  return newest;
}

/**
 * 按原始文件头魔数判断图片 MIME（零 Base64）。
 *
 * 支持 PNG / BMP / JPEG / GIF / WebP；未知格式按二进制处理，避免把损坏数据误标成图片。
 */
export function imageMimeFromBytes(bytes: Uint8Array): string {
  if (
    bytes.length >= 8 &&
    bytes[0] === 0x89 &&
    bytes[1] === 0x50 &&
    bytes[2] === 0x4e &&
    bytes[3] === 0x47 &&
    bytes[4] === 0x0d &&
    bytes[5] === 0x0a &&
    bytes[6] === 0x1a &&
    bytes[7] === 0x0a
  ) {
    return "image/png";
  }
  if (bytes.length >= 2 && bytes[0] === 0x42 && bytes[1] === 0x4d) {
    return "image/bmp";
  }
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
    return "image/jpeg";
  }
  if (
    bytes.length >= 6 &&
    bytes[0] === 0x47 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x38
  ) {
    return "image/gif";
  }
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46 &&
    bytes[8] === 0x57 &&
    bytes[9] === 0x45 &&
    bytes[10] === 0x42 &&
    bytes[11] === 0x50
  ) {
    return "image/webp";
  }
  return "application/octet-stream";
}
