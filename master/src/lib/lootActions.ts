// 抓取结果的写操作与排序查询：删除、批量另存、带排序的分页列表。
//
// 三个命令都在 master/src-tauri/src/commands/loot_ops.rs 暴露：
// - loot_delete：删除单条（库记录 + 产物目录内的落盘文件）
// - loot_query_ordered：与 loot_list 同形参数，额外接受 order
// - loot_save_many_to_download：逐条落盘到系统下载目录，成败分表回报
//
// 与 lib/commands.ts 的分工：那边只保留只读的列表 / 预览 / 单条另存，
// 本模块补写操作与排序，二者共用同一个 Tauri invoke 封装。

import { tauriInvoke } from "./apiClient";
import { normalizeLootQuery, type LootQuery } from "./lootApi";

/** 排序键：与 core 侧 LootOrder::parse 接受的 token 一一对应。 */
export type LootOrderKey =
  /** 主键倒序：最新入库在前，默认口径 */
  | "id_desc"
  /** 抓取时间倒序：同秒内再按主键倒序，跨设备时间线更直观 */
  | "captured_desc"
  /** 抓取时间正序：用于追溯最早一条抓取记录 */
  | "captured_asc";

/** 默认排序键：与 core 的默认口径（id 倒序）保持一致。 */
export const DEFAULT_LOOT_ORDER: LootOrderKey = "id_desc";

/** 删除回执：命令失败会直接 reject，成功时 deleted 恒为 true。 */
export interface LootDeleteResult {
  /** 是否已删除 */
  deleted: boolean;
  /** 被删除的条目主键，供前端核对 */
  id: number;
}

/** 批量另存成功的单条记录。 */
export interface LootSavedEntry {
  /** loot 主键 */
  id: number;
  /** 落盘后的绝对路径 */
  path: string;
}

/** 批量另存失败的单条记录。 */
export interface LootFailedEntry {
  /** loot 主键 */
  id: number;
  /** 中文错误原因，可直接进 Toast 的 warn / error 文案 */
  error: string;
}

/** 批量另存回执：成败分表，逐条失败不影响其余条目。 */
export interface LootSaveManyResult {
  /** 已成功落盘的条目 */
  saved: LootSavedEntry[];
  /** 失败的条目与原因 */
  failed: LootFailedEntry[];
}

/** 删除单条抓取结果（库记录 + 产物目录内的落盘文件）。 */
export async function lootDelete(id: number): Promise<LootDeleteResult> {
  return tauriInvoke<LootDeleteResult>("loot_delete", { id });
}

/**
 * 批量另存到系统下载目录。
 *
 * `names` 与 `ids` 按下标对齐；缺省时由 Rust 侧按条目信息推导文件名。
 * 空选择直接回空结果，省掉一次 IPC 往返（命令本身也会短路）。
 */
export async function lootSaveManyToDownload(
  ids: number[],
  names?: string[],
): Promise<LootSaveManyResult> {
  if (ids.length === 0) {
    return { saved: [], failed: [] };
  }
  const args: Record<string, unknown> = { ids };
  if (names !== undefined && names.length > 0) {
    args.names = names;
  }
  return tauriInvoke<LootSaveManyResult>("loot_save_many_to_download", args);
}

/**
 * 带排序的分页列表。
 *
 * 参数先从 LootQuery 归一出 snake_case（`agent_id` 等），再改写成 Tauri
 * 命令读取的 camelCase（`agentId`）；`name/file_path/since/until` 服务端不收，
 * 这里直接丢弃，避免静默失效。order 为默认值时不下发，交给 core 兜底。
 */
export async function lootListOrdered(
  params: LootQuery & { order?: LootOrderKey },
): Promise<unknown> {
  const normalized = normalizeLootQuery({
    kind: params.kind,
    agentId: params.agentId,
    limit: params.limit,
    offset: params.offset,
  });
  const args: Record<string, unknown> = {};
  if (typeof normalized.kind === "string") args.kind = normalized.kind;
  if (typeof normalized.agent_id === "string") args.agentId = normalized.agent_id;
  if (typeof normalized.limit === "number") args.limit = normalized.limit;
  if (typeof normalized.offset === "number") args.offset = normalized.offset;
  const order = params.order ?? DEFAULT_LOOT_ORDER;
  if (order !== DEFAULT_LOOT_ORDER) args.order = order;
  return tauriInvoke("loot_query_ordered", args);
}