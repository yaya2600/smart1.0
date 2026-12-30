// 首页概览的静态配置：页签与 8 列单行表头。
// 全部提成常量，避免 index.tsx 里散落字符串字面量，也方便其他页面复用文案。
import type { OverviewTab, SortKey } from "../../lib/sessionFilter";

/**
 * 概览页签定义：前三个是会话系统页签，后两个是远程目标页签。
 * 远程页签不参与会话筛选，页面层改用远程目标行渲染（见 RemoteTargetRow）。
 */
export const OVERVIEW_TABS: { key: OverviewTab; label: string }[] = [
  { key: "all", label: "全部" },
  { key: "windows", label: "Windows" },
  { key: "linux", label: "Linux" },
  { key: "ssh", label: "SSH" },
  { key: "rdp", label: "RDP" },
];

/** 表头列定义：顺序必须与 SessionRow / RemoteTargetRow 的 <td> 顺序严格一致。 */
export type HeaderColumn =
  | { kind: "sort"; key: SortKey; label: string; cssClass: string; align?: "right" }
  | { kind: "static"; label: string; cssClass: string; align?: "right" };

/**
 * 首页 8 列单行表头：
 * 会话/目标 · 主机 · 身份/权限 · 地址 · 进程/安装 · 系统 · 延迟 · 活跃。
 * 数值类列（延迟、活跃）统一右对齐 + tabular-nums。
 */
export const HEADER_COLUMNS: HeaderColumn[] = [
  { kind: "sort", key: "id", label: "会话 / 目标", cssClass: "col-id" },
  { kind: "sort", key: "host", label: "主机", cssClass: "col-host" },
  { kind: "static", label: "身份 / 权限", cssClass: "col-user" },
  { kind: "sort", key: "ip", label: "地址", cssClass: "col-ip" },
  { kind: "static", label: "进程 / 安装", cssClass: "col-procperm" },
  { kind: "static", label: "系统", cssClass: "col-os" },
  { kind: "static", label: "延迟", cssClass: "col-latency", align: "right" },
  { kind: "sort", key: "heartbeat", label: "活跃", cssClass: "col-heartbeat", align: "right" },
];
