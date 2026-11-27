// 会话总览的「单一列表」数据装配：Agent 会话与 SSH / RDP 目标合成一张表。
// 纯函数，不碰 React 与 Tauri，便于单测；页面只负责把结果投影成表格行。
// 关键口径：远程目标没有在线概念，「仅在线」只裁 Agent 会话；分页也只作用于会话行，
// 目标行固定排在会话行之后，避免目标被分页切走。
import type { SessionRecord } from "./sessionTypes.ts";
import type { RemoteTarget } from "./remoteApi.ts";
import { selectSessions, type FilterState } from "./sessionFilter.ts";

/** 统一列表里的一行：Agent 会话或远程目标。 */
export type OverviewRow =
  | { kind: "agent"; key: string; session: SessionRecord }
  | { kind: "remote"; key: string; target: RemoteTarget };

/** 一次装配的结果：拆开的两个数组供计数与分页复用，rows 是渲染顺序。 */
export interface OverviewRowSet {
  /** 命中筛选并已排序的 Agent 会话（未分页） */
  agents: SessionRecord[];
  /** 命中筛选并已排序的远程目标（不参与分页） */
  targets: RemoteTarget[];
  /** 渲染顺序：先会话、后目标 */
  rows: OverviewRow[];
}

/**
 * 远程目标是否命中当前页签与搜索词。
 * 页签口径：all 显示全部；ssh / rdp 只显示同协议；windows / linux 是会话页签，不含目标。
 */
export function targetMatchesFilter(target: RemoteTarget, state: FilterState): boolean {
  if (state.tab === "windows" || state.tab === "linux") return false;
  if (state.tab === "ssh" || state.tab === "rdp") {
    if (target.protocol !== state.tab) return false;
  }
  // 与 matchesFilter 同口径：比较前归一大小写，输入框原样回显不受影响
  const q = state.q.trim().toLowerCase();
  if (q) {
    // 与后端字段一一对应：备注、主机、用户名、协议名，用户记得哪个都能搜到
    const haystack = [target.title, target.host, target.username, target.protocol]
      .join(" ")
      .toLowerCase();
    if (!haystack.includes(q)) return false;
  }
  return true;
}

/** 目标排序：最近用过的靠前；从未用过的排最后，同时间按 id 倒序保持稳定。 */
function sortTargets(targets: RemoteTarget[]): RemoteTarget[] {
  return [...targets].sort((a, b) => {
    const al = a.lastUsedAtMs ?? -1;
    const bl = b.lastUsedAtMs ?? -1;
    if (al !== bl) return bl - al;
    return b.id - a.id;
  });
}

/** 装配统一列表：会话走原筛选/排序，目标走协议 + 搜索过滤。 */
export function buildOverviewRows(
  sessions: SessionRecord[],
  targets: RemoteTarget[],
  state: FilterState,
): OverviewRowSet {
  // 会话页签下 matchesFilter 对 ssh / rdp 恒 false，这里无需再判一次
  const agents = state.tab === "ssh" || state.tab === "rdp" ? [] : selectSessions(sessions, state);
  const visibleTargets = sortTargets(targets.filter((target) => targetMatchesFilter(target, state)));
  const rows: OverviewRow[] = [
    ...agents.map((session): OverviewRow => ({ kind: "agent", key: `agent-${session.id}`, session })),
    ...visibleTargets.map((target): OverviewRow => ({ kind: "remote", key: `remote-${target.id}`, target })),
  ];
  return { agents, targets: visibleTargets, rows };
}