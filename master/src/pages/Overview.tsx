// 首页：会话总览。逐段对照 pic/index.html 原型 main.content 复刻。
// 结构要点（原型 body 第 108-307 行）：
//   main.main → div.content → section.sessions（单一面板铺满，无统计带、无页头）
//   sessions = panel-head(页签+筛选+搜索) + table-wrap(表格/空态) + panel-foot(汇总+图例)
// M1 用本地演示数据；M2 换成 teamserver REST 拉取 + WebSocket 推送。
import { useEffect, useMemo, useRef, useState } from "react";
import type { SessionRecord } from "../data/mockSessions";
import { useSessions } from "../lib/useSessions";
import {
  INITIAL_FILTER,
  selectSessions,
  tabCounts,
  type FilterState,
  type OsTab,
  type SortKey,
} from "../lib/sessionFilter";
import { IconInbox, IconSearch, IconSortArrow } from "../components/icons";
import { FilterMenu, SessionRow } from "../components/SessionPanel";

/** 系统页签定义：顺序即原型 segmented 中按钮顺序。 */
const OS_TABS: { key: OsTab; label: string }[] = [
  { key: "all", label: "全部会话" },
  { key: "windows", label: "Windows" },
  { key: "linux", label: "Linux" },
];

/**
 * 表头列定义：顺序必须与 SessionRow 的 <td> 顺序严格一致，
 * 也与 pic/index.html 原型第 977-987 行一致（可排序列与静态列交错排列）。
 * kind=sort 的列渲染 th-sort 按钮，kind=static 的列只渲染标题。
 */
type HeaderColumn =
  | { kind: "sort"; key: SortKey; label: string; cssClass: string }
  | { kind: "static"; label: string; cssClass: string };

const HEADER_COLUMNS: HeaderColumn[] = [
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

/** 监听器筛选项：从演示数据里去重得出（原型写死 4 项）。 */
/** 监听器筛选项占位：真实候选项在组件内由当前数据去重得出。 */
const LISTENER_OPTIONS_FALLBACK = ["all"];

/** 监听器筛选项的界面文案：all 显示「全部」，其余显示监听器名。 */
const LISTENER_LABELS: Record<string, string> = {
  all: "全部",
};

/** 权限筛选项的界面文案。 */
const PERM_LABELS: Record<string, string> = {
  all: "全部",
  SYSTEM: "SYSTEM",
  管理员: "管理员",
  标准用户: "标准用户",
};

/** 面板脚汇总文案：原型格式「显示 N 个会话 · 共 M 个」。 */
function footText(visible: number, total: number): string {
  return "显示 " + visible + " 个会话 · 共 " + total + " 个";
}

/** 权限筛选项：原型固定 4 项。 */
const PERM_OPTIONS = ["all", "SYSTEM", "管理员", "标准用户"];

/** 表头 aria-sort 取值：原型按当前排序状态回填。 */
function ariaSort(key: SortKey, state: FilterState): "ascending" | "descending" | "none" {
  if (state.sortKey !== key) return "none";
  return state.sortDir === 1 ? "ascending" : "descending";
}

/**
 * 会话总览页。
 * @param onOpenDrawer 行点击后打开详情抽屉（由 App 持有抽屉状态）
 */
export function Overview({ onOpenDrawer }: { onOpenDrawer: (row: SessionRecord) => void }) {
  // 筛选 + 排序状态
  const [filter, setFilter] = useState<FilterState>(INITIAL_FILTER);
  // 当前选中会话 ID（行高亮）
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 真实会话数据：来自 teamserver REST，失败时回落到演示数据
  const { sessions, error, usingFallback, refresh } = useSessions();
  // 搜索框 DOM 引用：Ctrl+K 聚焦用
  const searchRef = useRef<HTMLInputElement>(null);

  // 页签计数：随数据源变化重算
  const counts = useMemo(() => tabCounts(sessions), [sessions]);

  // 可见会话：筛选 + 排序后的结果
  const visible = useMemo(() => selectSessions(sessions, filter), [filter, sessions]);

  // Ctrl+K 聚焦搜索框（原型快捷键）
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        searchRef.current?.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  // 切页签：原型同时把 listener/perm 复位为全部，此处保持一致
  const switchTab = (tab: OsTab) => {
    setFilter((prev) => ({ ...prev, tab, listener: "all", perm: "all" }));
  };

  // 点表头排序：同一列再次点击切换升/降序
  const toggleSort = (key: SortKey) => {
    setFilter((prev) => ({
      ...prev,
      sortKey: key,
      sortDir: prev.sortKey === key && prev.sortDir === 1 ? -1 : 1,
    }));
  };

  // 监听器筛选项：从当前数据里去重，避免演示数据里的监听器名污染真实视图
  const listenerOptions = useMemo(
    () => (sessions.length > 0 ? LISTENER_OPTIONS_FALLBACK.concat(Array.from(new Set(sessions.map((r) => r.listener)))) : LISTENER_OPTIONS_FALLBACK),
    [sessions],
  );

  // 空态判定
  const isEmpty = visible.length === 0;

  // 打开某行详情
  const openRow = (row: SessionRecord) => {
    setSelectedId(row.id);
    onOpenDrawer(row);
  };

  return (
    <section className="sessions" id="sessionsPanel" aria-label="会话列表">
      {/* 面板头：页签 + 两个筛选菜单 + 搜索框 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <div className="segmented" role="tablist" aria-label="按操作系统筛选">
            {OS_TABS.map((tab) => (
              <button
                key={tab.key}
                className={filter.tab === tab.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={filter.tab === tab.key}
                tabIndex={filter.tab === tab.key ? 0 : -1}
                onClick={() => switchTab(tab.key)}
              >
                {tab.label} <span className="seg-count">{counts[tab.key]}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="tools">
          <FilterMenu
            title="监听器"
            options={listenerOptions}
            labels={LISTENER_LABELS}
            value={filter.listener}
            onChange={(next) => setFilter((prev) => ({ ...prev, listener: next }))}
          />
          <FilterMenu
            title="权限"
            options={PERM_OPTIONS}
            labels={PERM_LABELS}
            value={filter.perm}
            onChange={(next) => setFilter((prev) => ({ ...prev, perm: next }))}
          />
          <div className="search-box">
            <IconSearch className="i-14" />
            <input
              ref={searchRef}
              type="search"
              placeholder="搜索主机、用户或 IP"
              aria-label="搜索会话"
              autoComplete="off"
              value={filter.q}
              onChange={(event) => setFilter((prev) => ({ ...prev, q: event.target.value }))}
            />
            <kbd>Ctrl K</kbd>
          </div>
        </div>
      </div>

      {/* 表格区：空态与表格互斥显示（原型 .table-wrap.is-empty 切换） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"} id="tableWrap">
        <table className="session-table" id="sessionTable">
          <thead>
            <tr>
              {HEADER_COLUMNS.map((col) =>
                col.kind === "sort" ? (
                  <th key={col.key} className={col.cssClass} aria-sort={ariaSort(col.key, filter)}>
                    <button
                      className={filter.sortKey === col.key ? "th-sort is-sorted" : "th-sort"}
                      onClick={() => toggleSort(col.key)}
                    >
                      {col.label}
                      <IconSortArrow className="i-12 sort-ico" />
                    </button>
                  </th>
                ) : (
                  <th key={col.cssClass} className={col.cssClass}>
                    {col.label}
                  </th>
                ),
              )}
            </tr>
          </thead>
          <tbody>
            {visible.map((row) => (
              <SessionRow key={row.id} row={row} selected={row.id === selectedId} onOpen={openRow} />
            ))}
          </tbody>
        </table>

        {/* 空态 */}
        <div className="empty">
          <div className="empty-icon">
            <IconInbox className="i-20" />
          </div>
          <h3>没有匹配的会话</h3>
          <p>调整筛选条件或搜索关键词后重试。</p>
          <button className="btn btn-soft" onClick={() => setFilter(INITIAL_FILTER)}>
            清除筛选
          </button>
        </div>
      </div>

      {/* 面板脚：汇总数 + 状态图例 + 最后同步 */}
      <footer className="panel-foot">
        <span>{isEmpty ? "没有匹配的会话" : footText(visible.length, sessions.length)}</span>
        <span className="foot-meta">
          <span className="legend-item is-active"><i className="legend-dot" aria-hidden="true" />活跃</span>
          <span className="legend-item is-sleep"><i className="legend-dot is-sleep" aria-hidden="true" />休眠</span>
          <span className="foot-sep" aria-hidden="true" />
          <span>
            最后同步{" "}
      <button className="foot-sync" type="button" onClick={() => void refresh()}>
        {error ? "重试" : usingFallback ? "演示数据" : "已连接"}
      </button>
          </span>
        </span>
      </footer>
    </section>
  );
}
