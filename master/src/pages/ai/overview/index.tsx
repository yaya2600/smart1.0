// 首页：会话总览 + 远程控制，合成一个界面。
// 页签分两类：全部会话 / Windows / Linux 渲染会话表格；SSH / RDP 渲染远程目标列表。
// 两类共用同一个 panel-head 与 filter.tab，切页签不换路由；点「连接」才跳到 /remote 的终端视图，
// 因为终端 / 画面需要独立全屏布局，塞在表格区里会牺牲键鼠精度。
// 数据：会话来自 useSessions，远程目标来自 useRemoteTargets；本文件只做状态编排。
import { useEffect, useMemo, useState } from "react";
import type { SessionRecord } from "../../../lib/sessionTypes";
import { useSessions } from "../../../lib/useSessions";
import {
  INITIAL_FILTER,
  onlineScope,
  selectSessions,
  tabCounts,
  type FilterState,
  type OsTab,
  type OverviewTab,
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
import type { RemoteProtocol } from "../../../lib/remoteApi";
import { remoteErrorText, useRemoteTargets } from "../../remote/useRemoteTargets";
import { OVERVIEW_TABS } from "./constants";
import { OverviewHeader } from "./OverviewHeader";
import { OverviewTable } from "./OverviewTable";
import { OverviewFooter } from "./OverviewFooter";
import { RemoteTargetsPanel } from "./RemoteTargetsPanel";
import { buildEmptyState } from "./emptyStateContent";
import { useBatchRuns } from "./useBatchRuns";

/**
 * 会话总览页。
 * @param onOpenDrawer 行点击后打开详情抽屉（由 App 持有抽屉状态）
 */
export function Overview({ onOpenDrawer }: { onOpenDrawer: (row: SessionRecord) => void }) {
  // 筛选与排序合并成一个对象，改动时整体替换以触发派生值重算。
  const [filter, setFilter] = useState<FilterState>(INITIAL_FILTER);
  // 当前选中会话 ID（行高亮）
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 真实会话数据：来自会话数据源，失败时只显示错误空态
  // 数据源返回值语义：sessions 是最近一次成功快照，error 非空时仍保留旧快照。
  const { sessions, error, loading, refresh } = useSessions();

  // 远程目标：会话页签也要拿，因为 SSH / RDP 页签的计数就来自这份列表。
  // 一个 hook 实例服务两个页签，切换页签不重复读库。
  const remote = useRemoteTargets();
  // 「新建会话」请求：值 = 待建协议，面板打开表单后立刻回调清空。
  // 不用递增信号，是因为从会话页签点「＋会话」时面板是刚挂载的，
  // 递增信号会在挂载那一刻被记成「已读」，这次请求就丢了。
  const [createRequest, setCreateRequest] = useState<RemoteProtocol | null>(null);

  /** 新建会话：不指定协议时默认落 SSH 页签。
   *  面板只在 SSH / RDP 页签挂载，从会话页签点「＋会话」必须先落到一个远程页签，
   *  弹窗里的协议分段按钮可随时切到 RDP。 */
  const requestCreateRemote = (protocol: RemoteProtocol = "ssh") => {
    setFilter((prev) => ({ ...prev, tab: protocol }));
    setCreateRequest(protocol);
  };

  // 页签计数：跟随「仅在线」开关裁剪，保证计数与表格行数口径一致
  // 计数与表格共用 onlineScope 裁剪，避免出现「Tab 显示 3 条、表里 0 条」的错位。
  const counts = useMemo(
    () => tabCounts(onlineScope(sessions, filter.onlineOnly)),
    [filter.onlineOnly, sessions],
  );

  // 在线会话数量：开关右侧的实时数字；口径固定为 status === "active"
  const onlineCount = useMemo(() => sessions.filter((row) => row.status === "active").length, [sessions]);

  // 五个页签的键、文案与计数：会话三个取 tabCounts，远程两个取目标列表，
  // 远程计数不受「仅在线」影响——目标不是会话，没有在线概念。
  const tabs = useMemo(
    () =>
      OVERVIEW_TABS.map((tab) => ({
        ...tab,
        count:
          tab.key === "ssh" || tab.key === "rdp"
            ? remote.targets.filter((target) => target.protocol === tab.key).length
            : counts[tab.key as OsTab],
      })),
    [counts, remote.targets],
  );

  // 可见会话：筛选 + 排序后的结果；远程页签下结果必为空（matchesFilter 恒 false），
  // 但下面的表格分支不会渲染，所以不影响布局。
  const visible = useMemo(() => selectSessions(sessions, filter), [filter, sessions]);

  // 客户端分页：全量筛选结果在前端切片，分页条放在表格后面的面板脚里
  const pager = useClientPager(visible);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 搜索 / 筛选 / 排序变化后回到第一页，避免停在旧页码看到空表
  useEffect(() => {
    // 依赖里带上 resetPage 而不是省略，防止 hook 内部实现更换后闭包到旧函数。
    resetPage();
  }, [filter, resetPage]);

  // 批量选择：可见键取「当前页」，全选与 Shift 区间都只作用于这一页
  const visibleKeys = useMemo(() => paged.map((row) => row.id), [paged]);
  const selection = useBatchSelection(visibleKeys);

  // 全局 Toast：批量结果与远程刷新失败共用一套三色提示
  const showToast = useToast();

  // 表头全选态：当前页全部勾选才算全选，部分勾选显示为 indeterminate
  const allVisibleSelected = paged.length > 0 && paged.every((row) => selection.selected.has(row.id));
  const someVisibleSelected = !allVisibleSelected && paged.some((row) => selection.selected.has(row.id));

  // 选中的真实会话；筛选变化后 hook 会自动剔除不可见项
  const pickedRows = useMemo(
    () => sessions.filter((row) => selection.selected.has(row.id)),
    [selection.selected, sessions],
  );
  // 在线/休眠拆分只用于弹窗文案与默认模式，不参与是否允许执行。
  const pickedActive = pickedRows.filter((row) => row.status === "active").length;
  const pickedSleep = pickedRows.length - pickedActive;
  // 可卸载判定来自家族能力表，前端不硬编码 agent 名字。
  const pickedUninstallable = pickedRows.filter(canUninstallSession);
  const pickedUninstallSkipped = pickedRows.length - pickedUninstallable.length;
  // 有在线会话就默认「优雅结束」，让 agent 有机会回执；
  // 否则默认「仅删除记录」，避免对着收不到命令的会话白等超时。
  const defaultBatchMode: BatchDeleteMode =
    pickedRows.length > 0 && pickedActive === 0 ? "deregister" : "graceful";

  // 两条批量流程的状态机统一收口到 hook
  const batch = useBatchRuns({
    pickedRows,
    retainOnly: selection.retainOnly,
    refresh,
    showToast,
  });

  // 切页签：只改 tab。会话分页与远程表单各自在子组件里，无需复位其他字段。
  const switchTab = (tab: OverviewTab) => setFilter((prev) => ({ ...prev, tab }));

  // 点表头排序：同一列再次点击切换升/降序
  const toggleSort = (key: SortKey) => {
    setFilter((prev) => ({
      ...prev,
      sortKey: key,
      sortDir: prev.sortKey === key && prev.sortDir === 1 ? -1 : 1,
    }));
  };

  // 表格区是否显示空态：加载中、没有任何会话、筛选后为空都算空态
  const isEmpty = loading || sessions.length === 0 || visible.length === 0;

  // 空态内容：按优先级从「加载中」到「筛选无结果」逐层判断，实现在 emptyStateContent.tsx
  const emptyState = buildEmptyState({
    loading,
    error,
    sessionCount: sessions.length,
    onlineCount,
    onlineOnly: filter.onlineOnly,
    refresh,
    setFilter,
  });

  // 打开某行详情：行点击既高亮本行，也把整行数据交给上层打开抽屉。
  const openRow = (row: SessionRecord) => {
    setSelectedId(row.id);
    onOpenDrawer(row);
  };

  // 远程页签：SSH / RDP 两页共用同一面板，靠 protocol 过滤目标
  const isRemoteTab = filter.tab === "ssh" || filter.tab === "rdp";

  return (
    <section className="sessions" id="sessionsPanel" aria-label="会话与远程目标">
      {/* 头部持有五个页签与工具区：会话页签给「仅在线 + 搜索 + 新建会话」，远程页签给「刷新 + 新建会话」 */}
      <OverviewHeader
        filter={filter}
        setFilter={setFilter}
        tabs={tabs}
        onlineCount={onlineCount}
        switchTab={switchTab}
        onCreateRemote={requestCreateRemote}
        onRefreshRemote={() =>
          void remote.reload().catch((cause) => showToast(`刷新失败：${remoteErrorText(cause)}`, "error"))
        }
      />

      {isRemoteTab ? (
        // key 用页签做标识：SSH / RDP 互换时清空面板内部的选中与表单状态，避免串协议
        <RemoteTargetsPanel
          key={filter.tab}
          api={remote}
          protocol={filter.tab as RemoteProtocol}
          createRequest={createRequest}
          onCreateConsumed={() => setCreateRequest(null)}
        />
      ) : (
        <>
          {/* 批量工具条：有勾选时才出现，避免常态占用表格高度 */}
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
            allVisibleSelected={allVisibleSelected}
            someVisibleSelected={someVisibleSelected}
            selection={selection}
            paged={paged}
            selectedId={selectedId}
            openRow={openRow}
            error={error}
            emptyState={emptyState}
            isEmpty={isEmpty}
          />

          {/* 面板脚承担分页：isEmpty 时切换为空态脚注 */}
          <OverviewFooter
            isEmpty={isEmpty}
            emptyFoot={emptyState.foot}
            visibleCount={visible.length}
            totalCount={sessions.length}
            pager={pager}
            loading={loading}
          />

          {/* 批量确认弹窗：只在打开时挂载，模式默认值随选区在线情况变化 */}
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
        </>
      )}
    </section>
  );
}
