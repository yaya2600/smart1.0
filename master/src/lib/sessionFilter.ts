// 会话列表的筛选与排序纯函数：从 pic/index.html 原型 JS 逐条等价移植。
// 抽成独立模块是为了可单测（AGENTS.md 测试规范第 1 条：先跑基线再改实现）。
//
// 原型来源：proto_script.js（本仓库 pic/index.html 内联脚本）第 50-89 行 applyFilters /
// sortValue / applySort 三个函数；此处保持判定条件完全一致，只把 DOM 读写换成入参/出参。
import type { SessionRecord } from "./sessionTypes";

/** 系统筛选页签：all=全部、windows=Windows、linux=Linux（原型 segmented 三个 tab）。 */
export type OsTab = "all" | "windows" | "linux";

/**
 * 会话总览页签：前三个是会话系统页签，ssh/rdp 是远程目标页签。
 * 远程目标不是会话行，所以这两个页签在会话筛选里恒不命中，
 * 由页面层改用远程目标列表渲染。
 */
export type OverviewTab = OsTab | "ssh" | "rdp";

/** 可排序字段：原型表头 th-sort 上 data-sort 出现的 5 个键。 */
export type SortKey = "id" | "host" | "ip" | "sleep" | "heartbeat";

/** 排序方向：1=升序，-1=降序。 */
export type SortDir = 1 | -1;

/** 筛选条件集合：一个对象的全部可见性输入。 */
export interface FilterState {
  /** 当前页签：系统页签或远程目标页签 */
  tab: OverviewTab;
  /** 在线筛选开关：true 时只保留心跳正常（Active）的会话 */
  onlineOnly: boolean;
  /** 搜索关键词（已 trim + toLowerCase） */
  q: string;
  /** 排序字段 */
  sortKey: SortKey;
  /** 排序方向 */
  sortDir: SortDir;
}

/** 初始筛选态：全部页签 + 心跳升序；「仅在线」默认打开，避免历史会话堆满首页。 */
export const INITIAL_FILTER: FilterState = {
  tab: "all",
  onlineOnly: true,
  q: "",
  sortKey: "heartbeat",
  sortDir: 1,
};

/**
 * 判断一条会话属于哪个系统页签。
 *
 * 优先看 OS 文本（与原型一致）；旧版服务端会把 Phantom 上报成
 * `Unknown`，此时按 Agent 家族和可执行文件路径兜底：Phantom 是 Linux，
 * Demon/Archon/Specter 是 Windows。macOS 等未知系统返回 other。
 */
function osFamily(row: SessionRecord): "windows" | "linux" | "other" {
  if (/^Windows/i.test(row.os)) return "windows";
  if (/Linux|Ubuntu/i.test(row.os)) return "linux";
  if (row.agent === "Phantom" || row.processPath?.startsWith("/")) return "linux";
  if (row.agent === "Specter" || row.agent === "Demon" || row.agent === "Archon") {
    return "windows";
  }
  return "other";
}

/** 按系统页签判定；计数与列表筛选共用，避免两处口径漂移。 */
function matchTab(row: SessionRecord, tab: OsTab): boolean {
  if (tab === "all") return true;
  return osFamily(row) === tab;
}

/**
 * 按「仅在线」开关裁剪数据。
 * 页签计数与列表筛选共用这一个函数，保证两处口径不会漂移。
 */
export function onlineScope(rows: SessionRecord[], onlineOnly: boolean): SessionRecord[] {
  return onlineOnly ? rows.filter((row) => row.status === "active") : rows;
}

/**
 * 单条会话是否命中筛选条件。
 * 判定顺序：在线开关 → 页签 → 搜索关键词。
 */
export function matchesFilter(row: SessionRecord, state: FilterState): boolean {
  if (state.onlineOnly && row.status !== "active") return false;
  // ssh/rdp 页签展示远程目标而不是会话，任何会话都不属于这两个页签
  if (state.tab === "ssh" || state.tab === "rdp") return false;
  if (!matchTab(row, state.tab)) return false;
  // 输入框回显保留用户原样大小写，比较时统一归一，避免大写关键词搜不到
  const q = state.q.trim().toLowerCase();
  if (q) {
    // 原型搜索 8 个字段拼接后做子串匹配（不含 os/perm/sleep 等可排序列）
    const haystack = [row.id, row.host, row.domain, row.user, row.ip, row.process, row.agent, row.listener]
      .join(" ")
      .toLowerCase();
    if (!haystack.includes(q)) return false;
  }
  return true;
}

/**
 * 取排序比较值：heartbeat/sleep 走数值，ip 走「点分十进制转 256 进制累加」，
 * 其余字段走小写字符串（原型对文本用 zh-Hans-CN 区域比较）。
 */
export function sortValue(row: SessionRecord, key: SortKey): number | string {
  if (key === "heartbeat" || key === "sleep") return row[key];
  if (key === "ip") {
    return row.ip.split(".").reduce((acc, part) => acc * 256 + Number(part), 0);
  }
  return String(row[key] || "").toLowerCase();
}

/**
 * 完整筛选 + 排序：返回新的数组，不改入参。
 * 先筛后排，与原型 applyFilters → applySort 的执行顺序一致。
 */
export function selectSessions(rows: SessionRecord[], state: FilterState): SessionRecord[] {
  const filtered = rows.filter((row) => matchesFilter(row, state));
  const dir = state.sortDir;
  return filtered.sort((a, b) => {
    const av = sortValue(a, state.sortKey);
    const bv = sortValue(b, state.sortKey);
    let cmp: number;
    if (typeof av === "number" && typeof bv === "number") {
      cmp = av - bv;
    } else {
      cmp = String(av).localeCompare(String(bv), "zh-Hans-CN");
    }
    return cmp * dir;
  });
}

/** 页签计数：原型载入时统计 Windows / Linux 条数并写入 seg-count。 */
export function tabCounts(rows: SessionRecord[]): Record<OsTab, number> {
  return {
    all: rows.length,
    windows: rows.filter((r) => osFamily(r) === "windows").length,
    linux: rows.filter((r) => osFamily(r) === "linux").length,
  };
}

/**
 * 心跳新鲜度分级：供列表行与图例着色。
 * 阈值与原型 CSS 分级一致：fresh≤30s、warm≤120s、stale>120s。
 */
export function heartbeatGrade(seconds: number): "fresh" | "warm" | "stale" {
  if (seconds <= 30) return "fresh";
  if (seconds <= 120) return "warm";
  return "stale";
}

/** 权限徽章样式类：SYSTEM=红、管理员=黄、标准用户=灰（原型 perm-pill 三态）。 */
export function permPillClass(perm: string): string {
  if (perm === "SYSTEM") return "perm-pill is-system";
  if (perm === "管理员") return "perm-pill is-admin";
  return "perm-pill is-user";
}
