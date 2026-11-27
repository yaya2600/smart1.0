// 首页：Agent 会话与 SSH / RDP 目标共用一张列表，页内就地开终端 / 桌面。
// 页签只改筛选口径：全部会话 / Windows / Linux / SSH / RDP；工具区固定「仅在线 → 搜索 → + 会话」。
// 点远程目标行不跳路由，直接把会话挂到右侧会话坞（窄屏自动落到列表下方），
// 因为键鼠精度要求终端 / 画面与列表同屏可见，来回跳页会打断操作。
// 数据：会话来自 useSessions，远程目标来自 useRemoteTargets；本文件只做状态编排。
import { useCallback, useEffect, useMemo, useState } from "react";
import type { SessionRecord } from "../../../lib/sessionTypes";
import { useSessions } from "../../../lib/useSessions";
import {
  INITIAL_FILTER,
  onlineScope,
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
import { useRemoteTargets } from "../../remote/useRemoteTargets";
import { buildOverviewRows } from "../../../lib/overviewRows";
import { OVERVIEW_TABS } from "./constants";
import { OverviewHeader } from "./OverviewHeader";
import { OverviewTable } from "./OverviewTable";
import { OverviewFooter } from "./OverviewFooter";
import { OverviewDock } from "./OverviewDock";
import { OverviewRemoteDialogs } from "./OverviewRemoteDialogs";
import { useRemoteTargetActions } from "./useRemoteTargetActions";
import { buildEmptyState } from "./emptyStateContent";
import { useBatchRuns } from "./useBatchRuns";
// 远程目标行、会话坞、远程弹窗共用远程页样式（协议徽章 / 凭据点 / 终端舞台）
import "../../remote/remote.css";

/**
 * 会话总览页。
 * @param onOpenDrawer 行点击后打开详情抽屉（由 App 持有抽屉状态）
 */
export function Overview({ onOpenDrawer }: { onOpenDrawer: (row: SessionRecord) => void }) {
  // 筛选与排序合并成一个对象，改动时整体替换以触发派生值重算。
  const [filter, setFilter] = useState<FilterState>(INITIAL_FILTER);
  // 当前选中会话 ID（行高亮，仅 Agent 行有详情抽屉）
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 真实会话数据：来自会话数据源，失败时只显示错误空态
  // 数据源返回值语义：sessions 是最近一次成功快照，error 非空时仍保留旧快照。
  const { sessions, error, loading, refresh } = useSessions();
  // 远程目标：与 Agent 会话共用一张表，切换页签不重复读库
  const remote = useRemoteTargets();

  // 会话坞：待选会话 id 由 SessionPane 消费；dockOpen 控制是否占位显示
  const [dockSessionId, setDockSessionId] = useState<number | null>(null);
  const [dockOpen, setDockOpen] = useState(false);
  const [dockFull, setDockFull] = useState(false);

  // 全局 Toast：批量结果、远程连接与表单保存共用一套三色提示
  const showToast = useToast();

  // 远程目标的连接 / 保存 / 删除统一收口到 hook（Toast 出口一并注入）
  const remoteActions = useRemoteTargetActions(remote, showToast);

  /** 新建会话：默认 SSH，弹窗里的协议分段可切到 RDP。 */
  const openCreate = useCallback((protocol: RemoteProtocol = "ssh") => {
    remoteActions.setForm({ mode: "create", protocol });
  }, [remoteActions]);

  // 页签计数：会话三个取 tabCounts（跟随「仅在线」裁剪，保证与表内 Agent 行数一致），
  // SSH / RDP 取目标协议计数——目标没有在线概念，不受开关影响。
  const counts = useMemo(
    () => tabCounts(onlineScope(sessions, filter.onlineOnly)),
    [filter.onlineOnly, sessions],
  );

  // 在线会话数量：开关右侧的实时数字；口径固定为 status === "active"
  const onlineCount = useMemo(() => sessions.filter((row) => row.status === "active").length, [sessions]);

  // 五个页签的键、文案与计数；全部会话 = Agent 会话 + 远程目标
  const tabs = useMemo(
    () =>
      OVERVIEW_TABS.map((tab) => ({
        ...tab,
        count:
          tab.key === "all"
            ? counts.all + remote.targets.length
            : tab.key === "ssh" || tab.key === "rdp"
              ? remote.targets.filter((target) => target.protocol === tab.key).length
              : counts[tab.key as OsTab],
      })),
    [counts, remote.targets],
  );

  // 统一列表：会话走原筛选 / 排序，目标走协议 + 搜索；一次装配供表格与计数共用
  const rowSet = useMemo(
    () => buildOverviewRows(sessions, remote.targets, filter),
    [sessions, remote.targets, filter],
  );

  // 客户端分页只作用于 Agent 会话；远程目标固定排在会话之后、完整展示
  const pager = useClientPager(rowSet.agents);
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

  // 切页签：只改 tab，分页复位由上面的 effect 统一处理
  const switchTab = (tab: OverviewTab) => setFilter((prev) => ({ ...prev, tab }));

  // 点表头排序：同一列再次点击切换升/降序
  const toggleSort = (key: SortKey) => {
    setFilter((prev) => ({
      ...prev,
      sortKey: key,
      sortDir: prev.sortKey === key && prev.sortDir === 1 ? -1 : 1,
    }));
  };

  // 整张表是否为空：加载中、筛完没有任何行都算空态；远程目标行同样计入行数
  const isEmpty = loading || rowSet.rows.length === 0;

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

  // 会话坞消费掉待选 id 后置空，避免重新挂载时反复尝试选中一个已被关掉的会话
  const handlePreferredConsumed = () => setDockSessionId(null);

  // Ctrl+Shift+F 切换会话坞全屏：输入框内不抢快捷键，避免打断中文输入
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!event.ctrlKey || !event.shiftKey || event.key.toLowerCase() !== "f") return;
      const target = event.target as HTMLElement | null;
      if (
        target !== null &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      event.preventDefault();
      setDockOpen(true);
      setDockFull((prev) => !prev);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const splitClass = dockOpen
    ? dockFull
      ? "overview-split is-dock is-full"
      : "overview-split is-dock"
    : "overview-split";

  return (
    <section className="sessions" id="sessionsPanel" aria-label="会话与远程目标">
      {/* 头部持有五个页签与固定工具区，页签切换不改布局 */}
      <OverviewHeader
        filter={filter}
        setFilter={setFilter}
        tabs={tabs}
        onlineCount={onlineCount}
        switchTab={switchTab}
        onCreateRemote={() => openCreate("ssh")}
      />

      <div className={splitClass}>
        <div className="overview-main">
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

          {/* 读取远程目标失败不影响会话表，单独一行告警 */}
          {remote.error ? (
            <div className="events-alert" role="alert">
              <span>读取远程目标失败：{remote.error}</span>
            </div>
          ) : null}

          {/* 表格只接收已算好的分页行、目标行与选择器，本身不做任何过滤 */}
          <OverviewTable
            filter={filter}
            toggleSort={toggleSort}
            allVisibleSelected={allVisibleSelected}
            someVisibleSelected={someVisibleSelected}
            selection={selection}
            paged={paged}
            targets={rowSet.targets}
            selectedId={selectedId}
            openRow={openRow}
            onConnectRemote={(target) =>
              void remoteActions.handleConnect(target, (sessionId) => {
                setDockSessionId(sessionId);
                setDockOpen(true);
              })
            }
            onEditRemote={(target) => remoteActions.setForm({ mode: "edit", target })}
            onDeleteRemote={remoteActions.setDeleteTarget}
            connectingId={remoteActions.connectingId}
            error={error}
            emptyState={emptyState}
            isEmpty={isEmpty}
          />

          {/* 面板脚承担分页：只统计 Agent 会话，目标行不参与分页 */}
          <OverviewFooter
            isEmpty={isEmpty}
            emptyFoot={emptyState.foot}
            visibleCount={rowSet.agents.length}
            totalCount={sessions.length}
            pager={pager}
            loading={loading}
          />
        </div>

        {/* 会话坞：首次连接前不占位；display 切换而不是卸载，避免终端重连丢上下文 */}
        <div className="overview-dock" style={{ display: dockOpen ? "flex" : "none" }}>
          <OverviewDock
            sessionId={dockSessionId}
            onConsumed={handlePreferredConsumed}
            connecting={remoteActions.connectingId !== null}
            fullscreen={dockFull}
            onToggleFullscreen={() => setDockFull((prev) => !prev)}
          />
        </div>
      </div>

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

      {/* 远程目标的新建 / 编辑 / 删除弹窗 */}
      <OverviewRemoteDialogs
        form={remoteActions.form}
        deleteTarget={remoteActions.deleteTarget}
        deleting={remoteActions.deleting}
        defaultProtocol={remoteActions.form?.mode === "create" ? remoteActions.form.protocol : "ssh"}
        onCloseForm={() => remoteActions.setForm(null)}
        onSubmit={remoteActions.handleSubmit}
        onCancelDelete={remoteActions.cancelDelete}
        onConfirmDelete={() => void remoteActions.handleConfirmDelete()}
      />
    </section>
  );
}