// 首页概览的静态配置：页签、表头、筛选项。
// 全部提成常量，避免 index.tsx 里散落字符串字面量，也方便其他页面复用文案。
import type { OsTab, SortKey } from "../../../lib/sessionFilter";

/** 系统页签定义：顺序即原型 segmented 中按钮顺序。 */
export const OS_TABS: { key: OsTab; label: string }[] = [
  { key: "all", label: "全部会话" },
  { key: "windows", label: "Windows" },
  { key: "linux", label: "Linux" },
];

/**
 * 表头列定义：顺序必须与 SessionRow 的 <td> 顺序严格一致，
 * 也与原型表格一致（可排序列与静态列交错排列）。
 */
export type HeaderColumn =
  | { kind: "sort"; key: SortKey; label: string; cssClass: string }
  | { kind: "static"; label: string; cssClass: string };

/** 表头九列；kind=sort 渲染排序按钮，kind=static 只渲染标题。 */
export const HEADER_COLUMNS: HeaderColumn[] = [
  { kind: "sort", key: "id", label: "会话", cssClass: "col-id" },
  { kind: "sort", key: "host", label: "主机", cssClass: "col-host" },
  { kind: "static", label: "用户", cssClass: "col-user" },
  { kind: "sort", key: "ip", label: "IP 地址", cssClass: "col-ip" },
  { kind: "static", label: "进程 / PID", cssClass: "col-process" },
  { kind: "static", label: "操作系统", cssClass: "col-os" },
  { kind: "static", label: "权限", cssClass: "col-perm" },
  { kind: "sort", key: "sleep", label: "睡眠 / 抖动", cssClass: "col-sleep" },
  { kind: "sort", key: "heartbeat", label: "最后心跳", cssClass: "col-heartbeat" },
];

/** 监听器筛选项的固定首项：all 表示不限。 */
// 监听器列表来自运行期，首项必须先占位，下拉框才能在数据到达前正常渲染。
export const LISTENER_OPTIONS_BASE = ["all"];

/** 监听器筛选项的界面文案：all 显示「全部」，其余显示监听器名。 */
export const LISTENER_LABELS: Record<string, string> = {
  all: "全部",
};

/** 权限筛选项的界面文案。 */
export const PERM_LABELS: Record<string, string> = {
  all: "全部",
  SYSTEM: "SYSTEM",
  管理员: "管理员",
  标准用户: "标准用户",
};

/** 权限筛选项：原型固定 4 项。 */
// 顺序与原型一致，`all` 永远排第一；新增权限级别时同步补 PERM_LABELS。
export const PERM_OPTIONS = ["all", "SYSTEM", "管理员", "标准用户"];
