// 首页概览的静态配置：页签与表头。
// 全部提成常量，避免 index.tsx 里散落字符串字面量，也方便其他页面复用文案。
import type { OverviewTab, SortKey } from "../../../lib/sessionFilter";

/**
 * 概览页签定义：前三个是会话系统页签，后两个是远程目标页签。
 * 远程页签不参与会话筛选，页面层改用远程目标行渲染（见 RemoteTargetRow）。
 * 计数不写在这里：会话计数来自 tabCounts，远程计数来自目标列表，渲染时再拼。
 */
export const OVERVIEW_TABS: { key: OverviewTab; label: string }[] = [
  { key: "all", label: "全部会话" },
  { key: "windows", label: "Windows" },
  { key: "linux", label: "Linux" },
  { key: "ssh", label: "SSH" },
  { key: "rdp", label: "RDP" },
];

/**
 * 表头列定义：顺序必须与 SessionRow 的 <td> 顺序严格一致，
 * 也与原型表格一致（可排序列与静态列交错排列）。
 */
export type HeaderColumn =
  | { kind: "sort"; key: SortKey; label: string; cssClass: string }
  | { kind: "static"; label: string; cssClass: string };

/**
 * 表头八列；kind=sort 渲染排序按钮，kind=static 只渲染标题。
 * 「进程 / PID」与「权限」合成一列：这两项永远一起看（提权判断靠进程名 + 权限级别），
 * 拆两列会让窄屏先丢信息；合并后单行 22% 宽，Agent 与远程目标同构。
 */
export const HEADER_COLUMNS: HeaderColumn[] = [
  { kind: "sort", key: "id", label: "会话", cssClass: "col-id" },
  { kind: "sort", key: "host", label: "主机", cssClass: "col-host" },
  { kind: "static", label: "用户", cssClass: "col-user" },
  { kind: "sort", key: "ip", label: "IP 地址", cssClass: "col-ip" },
  { kind: "static", label: "进程 · 权限", cssClass: "col-procperm" },
  { kind: "static", label: "操作系统", cssClass: "col-os" },
  { kind: "sort", key: "sleep", label: "睡眠 / 抖动", cssClass: "col-sleep" },
  { kind: "sort", key: "heartbeat", label: "最后心跳", cssClass: "col-heartbeat" },
];
