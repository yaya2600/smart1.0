// 抓取结果页的常量与纯函数：页签、排序、列定义、本页过滤、命令参数、错误文案。
//
// 服务端只接受 kind / agentId / limit / offset / order 几个键（见 lib/lootApi.ts
// 的 normalizeLootQuery 说明），所以 name 关键字只能在本页做前端过滤，
// 其余筛选（类型页签、Agent、排序、分页）都交给 loot_query_ordered。

import { DEFAULT_LOOT_PAGE_SIZE, normalizeLootQuery, type LootItem } from "../../lib/lootApi";

/** 默认每页条数：显式写 50，与 core 的默认分页保持一致。 */
export const DEFAULT_PAGE_SIZE = DEFAULT_LOOT_PAGE_SIZE;

/**
 * 页签键：只有「文件下载」和「凭据」两档，值原样发给服务端 kind 参数。
 *
 * 为什么不设「全部」：服务端 kind 过滤是子串匹配（core/src/database/loot.rs
 * 的 kind_contains），单个 kind 值表达不了「文件 + 凭据」的并集；硬塞空串
 * 又会把截图一起带出来。所以页面固定落在其中一档，用两档切换代替三档加全部。
 */
export type LootTabKey = "download" | "credential";

/** 页签定义：顺序即按钮顺序，key 原样发给列表命令。 */
export const LOOT_TABS: { key: LootTabKey; label: string }[] = [
  { key: "download", label: "文件下载" },
  { key: "credential", label: "凭据" },
];

/** 排序键：与 lib/lootActions.ts 的 LootOrderKey 同值，避免两处定义漂移。 */
export type LootOrderKey = "id_desc" | "captured_desc" | "captured_asc";

/** 排序下拉选项：顺序即界面顺序，key 原样发给 loot_query_ordered。 */
export const LOOT_ORDER_OPTIONS: { key: LootOrderKey; label: string }[] = [
  { key: "id_desc", label: "最新入库" },
  { key: "captured_desc", label: "抓取时间↓" },
  { key: "captured_asc", label: "抓取时间↑" },
];

/** 表头列定义：7 列精简版（去掉 ID 与「可预览」两列废话），顺序必须与 LootTable 行内 <td> 一致。 */
export const LOOT_COLUMNS: { className: string; label: string; align?: "right" }[] = [
  { className: "col-select", label: "" },
  { className: "col-name", label: "名称" },
  { className: "col-kind", label: "类型" },
  { className: "col-agent", label: "Agent" },
  { className: "col-size", label: "大小", align: "right" },
  { className: "col-time", label: "抓取时间", align: "right" },
  { className: "col-actions", label: "", align: "right" },
];

/** 已知 kind 集合：只有这些值允许直接拼进 class，其余统一归到 other。 */
const KNOWN_KINDS: readonly string[] = [
  "screenshot",
  "download",
  "credential",
  "hash",
  "note",
  "text",
  "log",
  "keylog",
  "clipboard",
];

/** kind → 徽章配色类名；防止服务端新增类型时把任意字符串拼进 DOM class。 */
export function kindClass(kind: string): string {
  return KNOWN_KINDS.includes(kind) ? kind : "other";
}

/**
 * 把页面状态折成 `loot_list` 的参数。
 *
 * 先走 normalizeLootQuery 做空串剔除与 limit 夹取，再把 `agent_id` 改名成
 * Rust 侧读取的 `agentId`；`name` / `file_path` / `since` / `until` 服务端不收，
 * 留在参数里只会静默失效，因此这里只输出四键。
 */
export function buildListParams(
  kind: LootTabKey,
  agentId: string,
  limit: number,
  offset: number,
): Record<string, unknown> {
  const normalized = normalizeLootQuery({ kind, agentId, limit, offset });
  const params: Record<string, unknown> = {
    limit: normalized.limit,
    offset: normalized.offset,
  };
  if (typeof normalized.kind === "string") {
    params.kind = normalized.kind;
  }
  if (typeof normalized.agent_id === "string") {
    params.agentId = normalized.agent_id;
  }
  return params;
}

/**
 * 按名称 / 路径做本页过滤。
 *
 * 关键字空串直接返回原数组；比较前去空白并转小写，
 * name 与 filePath 任一命中即保留，方便按目录片段找文件。
 */
export function filterLootByName(items: LootItem[], query: string): LootItem[] {
  const needle = query.trim().toLowerCase();
  if (needle === "") {
    return items;
  }
  return items.filter((item) => {
    const name = item.name.toLowerCase();
    const path = item.filePath.toLowerCase();
    return name.includes(needle) || path.includes(needle);
  });
}

/** 是否有可预览正文：内联数据或落盘数据任一存在即可。 */
export function canPreview(item: LootItem): boolean {
  return item.hasData || item.hasInlineData;
}

/** 把错误对象转成可展示文案，兼容字符串与 Error。 */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
