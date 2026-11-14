// 首页：会话总览。逐段对照原型 main.content 复刻。
// 结构：panel-head（页签 + 筛选 + 搜索）+ 批量工具条 + 表格/空态 + 面板脚 + 两个批量弹窗。
// 数据全部来自会话数据源 hook；本文件只做状态编排，拆分细节在 constants / helpers / 子组件里。
// 只用四个基础钩子：状态、派生值、DOM 引用、副作用；
// 会话数据与分页逻辑都在外部 hook 里，本文件保持可读。
import { useEffect, useMemo, useRef, useState } from "react";
import type { SessionRecord } from "../../../lib/sessionTypes";
import { useSessions } from "../../../lib/useSessions";
import {
  INITIAL_FILTER,
  onlineScope,
  selectSessions,
  tabCounts,
  type FilterState,
  type OsTab,
  type SortKey,
} from "../../../lib/sessionFilter";
import { useBatchSelection } from "../../../lib/useBatchSelection";
import { useClientPager } from "../../../lib/useClientPager";
import { useToast } from "../../../components/ui/toast";
import { BatchSessionBar } from "../../../components/BatchSessionBar";
import { BatchSessionDialog } from "../../../components/BatchSessionDialog";
import { BatchUninstallDialog } from "../../../components/BatchUninstallDialog";
import { canUninstallSession } from "../../../lib/uninstallAgent";
import type { BatchDeleteMode } from "../../../lib/batchAgentActions";
import { LISTENER_OPTIONS_BASE } from "./constants";
import { syncTextOf } from "./helpers";
import { OverviewHeader } from "./OverviewHeader";
import { OverviewTable } from "./OverviewTable";
import { OverviewFooter } from "./OverviewFooter";
import { buildEmptyState } from "./emptyStateContent";
import { useBatchRuns } from "./useBatchRuns";

/** Ctrl+K 快捷键按键：与原型一致，聚焦搜索框。 */
const SEARCH_HOTKEY = "k";

/**
 * 会话总览页。
 * @param onOpenDrawer 行点击后打开详情抽屉（由 App 持有抽屉状态）
 */
export function Overview({ onOpenDrawer }: { onOpenDrawer: (row: SessionRecord) => void }) {
  // 筛选 + 排序状态
  // 筛选与排序合并成一个对象，改动时整体替换以触发派生值重算。
  const [filter, setFilter] = useState<FilterState>(INITIAL_FILTER);
  // 当前选中会话 ID（行高亮）
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 真实会话数据：来自会话数据源，失败时只显示错误空态
  // 数据源返回值语义：sessions 是最近一次成功快照，error 非空时仍保留旧快照，
  // lastSyncedAt 只用于面板脚的「上次同步」文案。
  const { sessions, error, loading, lastSyncedAt, refresh } = useSessions();
  // 搜索框 DOM 引用：Ctrl+K 聚焦用
  const searchRef = useRef<HTMLInputElement>(null);

  // 页签计数：跟随「仅在线」开关裁剪，保证计数与表格行数口径一致
  // 计数与表格共用 onlineScope 裁剪，避免出现「Tab 显示 3 条、表里 0 条」的错位。
  // 依赖只有在线开关与会话快照，页签内切换不会重算。
  const counts = useMemo(
    () => tabCounts(onlineScope(sessions, filter.onlineOnly)),
    [filter.onlineOnly, sessions],
  );

  // 在线会话数量：开关右侧的实时数字
  // 在线口径固定为 status === "active"，与页签计数里的在线 Tab 同源。
  const onlineCount = useMemo(
    () => sessions.filter((row) => row.status === "active").length,
    [sessions],
  );

  // 可见会话：筛选 + 排序后的结果
  // 筛选、搜索、排序一步到位；下游分页与批量都基于这个结果，不再各自过滤。
  const visible = useMemo(() => selectSessions(sessions, filter), [filter, sessions]);

  // 客户端分页：全量筛选结果在前端切片，分页条放在表格后面的面板脚里
  // 分页是纯客户端切片：数据量来自本地数据库，几十到几百条不需要服务端分页。
  // paged 是当前页行，visible 是过滤后的全量，两者用途不同不要混用。
  const pager = useClientPager(visible);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 搜索 / 筛选 / 排序变化后回到第一页，避免停在旧页码看到空表
  useEffect(() => {
  // 依赖里带上 resetPage 而不是省略，防止 hook 内部实现更换后闭包到旧函数。
    resetPage();
  }, [filter, resetPage]);

  // 批量选择：可见键取「当前页」，全选与 Shift 区间都只作用于这一页
  // 全选与 Shift 区间都基于当前页键集合，翻页后选择不会跨页累积，
  // 这是有意为之：批量动作作用对象必须与用户眼前看到的行一致。
  const visibleKeys = useMemo(() => paged.map((row) => row.id), [paged]);
  const selection = useBatchSelection(visibleKeys);

  // 表头全选框引用：部分选中时显示 indeterminate（原生 checkbox 只能这样设置）
  // indeterminate 是 DOM 属性而非 React 属性，只能拿引用手动设置。
  const selectAllRef = useRef<HTMLInputElement>(null);
  // 全局 Toast：批量结果按成功 / 部分失败 / 全失败三色提示
  const showToast = useToast();

  // 表头全选态：当前页全部勾选才算全选，部分勾选显示为 indeterminate
  // 两个布尔值互斥：全选时不算部分选中，否则勾选框会同时呈现两种态。
  const allVisibleSelected =
    paged.length > 0 && paged.every((row) => selection.selected.has(row.id));
  const someVisibleSelected =
    !allVisibleSelected && paged.some((row) => selection.selected.has(row.id));

  useEffect(() => {
    if (selectAllRef.current) {
  // 放在副作用里而不是渲染期，避免每次渲染都写 DOM 造成无谓重排。
      selectAllRef.current.indeterminate = someVisibleSelected;
    }
  }, [someVisibleSelected]);

  // 选中的真实会话；筛选变化后 hook 会自动剔除不可见项
  // 以会话 ID 反查真实行对象，选中集合只存 ID，数据刷新后仍能对上最新内容。
  const pickedRows = useMemo(
    () => sessions.filter((row) => selection.selected.has(row.id)),
    [selection.selected, sessions],
  );
  // 在线/休眠拆分只用于弹窗文案与默认模式，不参与是否允许执行。
  const pickedActive = pickedRows.filter((row) => row.status === "active").length;
  const pickedSleep = pickedRows.length - pickedActive;
  // 批量卸载对四类家族都开放；休眠会话在弹窗里明确标为跳过
  // 可卸载判定来自家族能力表，前端不硬编码 agent 名字。
  const pickedUninstallable = pickedRows.filter(canUninstallSession);
  const pickedUninstallSkipped = pickedRows.length - pickedUninstallable.length;
  // 全是离线记录时默认「仅删除记录」：对收不到命令的 agent 做优雅结束只会白等
  // 有在线会话就默认「优雅结束」，让 agent 有机会回执；
  // 否则默认「仅删除记录」，避免对着收不到命令的会话白等超时。
  const defaultBatchMode: BatchDeleteMode =
    pickedRows.length > 0 && pickedActive === 0 ? "deregister" : "graceful";

  // 两条批量流程的状态机统一收口到 hook
  // hook 内部串行执行并逐条更新进度，这里只把选中项、刷新回调与 Toast 注入。
  const batch = useBatchRuns({
    pickedRows,
    retainOnly: selection.retainOnly,
    refresh,
    showToast,
  });

  // Ctrl+K 聚焦搜索框（原型快捷键）
  useEffect(() => {
  // Meta 键一并判断，兼容 macOS 上的 Command+K。
  // 阻止默认行为，否则浏览器会抢走快捷键（例如聚焦地址栏）。
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === SEARCH_HOTKEY) {
        event.preventDefault();
        searchRef.current?.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  // 切页签：原型同时把 listener/perm 复位为全部，此处保持一致
  // 页签与两个下拉是同一组筛选，切页签时一并复位，避免组合出空集。
  const switchTab = (tab: OsTab) => {
    setFilter((prev) => ({ ...prev, tab, listener: "all", perm: "all" }));
  };

  // 点表头排序：同一列再次点击切换升/降序
  // 同列再点切换方向，换列则重置为升序；方向用 1 / -1 表示，
  // 与 sessionFilter 里的乘法比较口径保持一致。
  const toggleSort = (key: SortKey) => {
    setFilter((prev) => ({
      ...prev,
      sortKey: key,
      sortDir: prev.sortKey === key && prev.sortDir === 1 ? -1 : 1,
    }));
  };

  // 监听器筛选项：从真实数据里去重，避免出现当前环境不存在的监听器名
  // 基础选项保底（即使当前没有会话也能选），再用真实数据去重补齐，
  // 顺序固定为「基础项在前、动态项在后」，避免下拉每次渲染跳动。
  const listenerOptions = useMemo(
    () =>
      sessions.length > 0
        ? LISTENER_OPTIONS_BASE.concat(Array.from(new Set(sessions.map((r) => r.listener))))
        : LISTENER_OPTIONS_BASE,
    [sessions],
  );

  // 表格区是否显示空态：加载中、没有任何会话、筛选后为空都算空态
  // 三态合一：首屏加载、确实没有会话、筛选后无结果，
  // 表格与面板脚都读这一个标志，保证空态与分页条不会同时出现。
  const isEmpty = loading || sessions.length === 0 || visible.length === 0;

  // 空态内容：按优先级从「加载中」到「筛选无结果」逐层判断，实现在 emptyStateContent.tsx
  // 空态文案与按钮由纯函数生成，便于单测覆盖各分支；
  // 这里只传当前状态和两个动作（刷新、重置筛选）。
  const emptyState = buildEmptyState({
    loading,
    error,
    sessionCount: sessions.length,
    onlineCount,
    onlineOnly: filter.onlineOnly,
    refresh,
    setFilter,
  });

  // 打开某行详情
  // 行点击既高亮本行，也把整行数据交给上层打开抽屉；
  // 抽屉状态由 App 持有，本页只负责发起。
  const openRow = (row: SessionRecord) => {
    setSelectedId(row.id);
    onOpenDrawer(row);
  };

  // 面板脚同步文案：加载中 / 失败 / 相对时间 / 尚未同步
  // 文案优先级：加载中 > 失败 > 相对时间 > 尚未同步。
  const syncText = syncTextOf(loading, error, lastSyncedAt);

  // 结构自上而下：头部 → 条件批量条 → 表格 → 面板脚 → 两个条件弹窗。
  // 条件块都用三元而非 &&，避免 0 或空串被当作可渲染节点。
  return (
    <section className="sessions" id="sessionsPanel" aria-label="会话列表">
      {/* 头部持有页签、下拉、搜索框；searchRef 透传用于 Ctrl+K 聚焦 */}
      <OverviewHeader
        filter={filter}
        setFilter={setFilter}
        counts={counts}
        onlineCount={onlineCount}
        listenerOptions={listenerOptions}
        switchTab={switchTab}
        searchRef={searchRef}
      />

      {/* 批量工具条：有勾选时才出现，避免常态占用表格高度 */}
      {/* 批量条随选区出现；计数用真实行数而非 ID 数，避免残留 ID 造成虚高 */}
      {pickedRows.length > 0 ? (
        <BatchSessionBar
          count={pickedRows.length}
          running={batch.batchRunning || batch.batchUninstallRunning}
          onClear={selection.clear}
          onOpen={() => batch.setBatchOpen(true)}
          onOpenUninstall={() => batch.setBatchUninstallOpen(true)}
        />
      ) : null}

      {/* 表格只接收已算好的分页行与选择器，本身不做任何过滤 */}
      <OverviewTable
        filter={filter}
        toggleSort={toggleSort}
        selectAllRef={selectAllRef}
        allVisibleSelected={allVisibleSelected}
        selection={selection}
        paged={paged}
        selectedId={selectedId}
        openRow={openRow}
        error={error}
        emptyState={emptyState}
        isEmpty={isEmpty}
      />

      {/* 面板脚同时承担分页与同步文案：isEmpty 时切换为空态脚注 */}
      <OverviewFooter
        isEmpty={isEmpty}
        emptyFoot={emptyState.foot}
        visibleCount={visible.length}
        totalCount={sessions.length}
        syncText={syncText}
        pager={pager}
        loading={loading}
      />

      {/* 批量确认弹窗：只在打开时挂载，模式默认值随选区在线情况变化 */}
      {/* 两个弹窗共用同一份进度状态，同时打开会被置灰阻止二次提交 */}
      {batch.batchOpen ? (
        <BatchSessionDialog
          selectedCount={pickedRows.length}
          activeCount={pickedActive}
          sleepCount={pickedSleep}
          defaultMode={defaultBatchMode}
          running={batch.batchRunning}
          progress={batch.batchProgress}
          onClose={() => batch.setBatchOpen(false)}
          onConfirm={(mode) => void batch.runBatch(mode)}
        />
      ) : null}

      {/* 批量卸载弹窗：按家族分派，休眠项在弹窗内标为跳过 */}
      {/* 卸载弹窗展示家族列表与跳过数，确认后才会真正下发命令 */}
      {batch.batchUninstallOpen ? (
        <BatchUninstallDialog
          selectedCount={pickedRows.length}
          readyCount={pickedUninstallable.length}
          skippedCount={pickedUninstallSkipped}
          families={Array.from(new Set(pickedUninstallable.map((row) => row.agent)))}
          running={batch.batchUninstallRunning}
          progress={batch.batchUninstallProgress}
          onClose={() => batch.setBatchUninstallOpen(false)}
          onConfirm={(mode) => void batch.runBatchUninstall(mode)}
        />
      ) : null}
    </section>
  );
}
