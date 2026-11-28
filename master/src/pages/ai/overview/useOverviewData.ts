// 概览页的派生数据：页签计数、统一行集、空态内容。
// index.tsx 只做状态编排；这一层不读库、不发请求，全部由入参现算。
import { useMemo, type Dispatch, type SetStateAction } from "react";
import type { SessionRecord } from "../../../lib/sessionTypes";
import type { RemoteTarget } from "../../../lib/remoteApi";
import {
  onlineScope,
  tabCounts,
  type FilterState,
  type OsTab,
  type OverviewTab,
} from "../../../lib/sessionFilter";
import { buildOverviewRows } from "../../../lib/overviewRows";
import { OVERVIEW_TABS } from "./constants";
import { buildEmptyState } from "./emptyStateContent";

/** 派生数据的入参：页面持有状态，这里只算不存。 */
export interface OverviewDataArgs {
  /** 最近一次成功快照的 Agent 会话 */
  sessions: SessionRecord[];
  /** SSH / RDP 目标（与会话共用一张表） */
  targets: RemoteTarget[];
  /** 当前筛选与排序 */
  filter: FilterState;
  /** 空态里的「清除筛选」按钮需要改筛选 */
  setFilter: Dispatch<SetStateAction<FilterState>>;
  /** 会话是否仍在首次加载 */
  loading: boolean;
  /** 会话读取错误原文 */
  error: string | null;
  /** 空态里的「重试」按钮 */
  refresh: () => Promise<void>;
  /** 空态里的「新建会话」按钮 */
  onCreateRemote: () => void;
}

/** 表格页签的展示项：键、文案、计数。 */
export interface OverviewTabItem {
  key: OverviewTab;
  label: string;
  count: number;
}

/** 派生数据集合。 */
export interface OverviewData {
  /** 在线会话数（status === "active"），用于开关右侧数字 */
  onlineCount: number;
  /** 五个页签（内含计数） */
  tabs: OverviewTabItem[];
  /** 统一行集：agents 参与分页，targets 固定排在后面 */
  rowSet: ReturnType<typeof buildOverviewRows>;
  /** 整张表是否为空（加载中或无任何行） */
  isEmpty: boolean;
  /** 空态视图模型 */
  emptyState: ReturnType<typeof buildEmptyState>;
}

export function useOverviewData({
  sessions,
  targets,
  filter,
  setFilter,
  loading,
  error,
  refresh,
  onCreateRemote,
}: OverviewDataArgs): OverviewData {
  // 页签计数：会话三个取 tabCounts（跟随「仅在线」裁剪），SSH / RDP 取协议计数。
  // 目标没有在线概念，不受开关影响。
  const tabs = useMemo(() => {
    const counts = tabCounts(onlineScope(sessions, filter.onlineOnly));
    return OVERVIEW_TABS.map((tab) => ({
      ...tab,
      count:
        tab.key === "all"
          ? counts.all + targets.length
          : tab.key === "ssh" || tab.key === "rdp"
            ? targets.filter((target) => target.protocol === tab.key).length
            : counts[tab.key as OsTab],
    }));
  }, [filter.onlineOnly, sessions, targets]);

  // 在线会话数：口径固定为 status === "active"，与批量文案保持一致。
  const onlineCount = useMemo(
    () => sessions.filter((row) => row.status === "active").length,
    [sessions],
  );

  // 统一列表：会话走筛选 / 排序，目标走协议 + 搜索，一次装配给表格与页脚共用。
  const rowSet = useMemo(
    () => buildOverviewRows(sessions, targets, filter),
    [sessions, targets, filter],
  );

  // 加载中、筛完没有任何行都算空态；远程目标行同样计入行数。
  const isEmpty = loading || rowSet.rows.length === 0;

  // 空态内容按优先级逐层判断，实现在 emptyStateContent.tsx。
  const emptyState = buildEmptyState({
    loading,
    error,
    sessionCount: sessions.length,
    onlineCount,
    onlineOnly: filter.onlineOnly,
    refresh,
    setFilter,
    onCreateRemote,
  });

  return { onlineCount, tabs, rowSet, isEmpty, emptyState };
}
