// 首页：Agent 会话与 SSH / RDP 目标共用一张列表，页内就地开终端 / 桌面。
// 页签只改筛选口径：全部会话 / Windows / Linux / SSH / RDP；工具区固定「仅在线 → 搜索 → + 会话」。
// 点远程目标行不跳路由，直接把会话挂到右侧会话坞（窄屏自动落到列表下方），
// 因为键鼠精度要求终端 / 画面与列表同屏可见，来回跳页会打断操作。
// 右键菜单出「终端 / 桌面 / 文件 / 进程 + 连接 / 编辑 / 删除」与「主机详情」；
// 左键只做选中高亮，详情由右键菜单打开贴页脚的浮动窗口。
// 数据：会话来自 useSessions，远程目标来自 useRemoteTargets；本文件只做状态编排。
import { Suspense, lazy, useCallback, useEffect, useMemo, useState } from "react";
import { cn } from "../../lib/utils";

import { useSessions } from "../../lib/useSessions";
import { INITIAL_FILTER, type FilterState, type OverviewTab, type SortKey } from "../../lib/sessionFilter";
import { useBatchSelection } from "../../lib/useBatchSelection";
import { useClientPager } from "../../lib/useClientPager";
import { useToast } from "../../components/ui/toast";
import { BatchSessionBar } from "../../components/BatchSessionBar";
import { canUninstallSession } from "../../lib/uninstallAgent";
import type { BatchDeleteMode } from "../../lib/batchAgentActions";
import type { RemoteProtocol } from "../../lib/remoteApi";
import type { ScreenUdpEndpoint } from "../../lib/screenStreamCommand";
import {
  WORKBENCH_FOCUS_EVENT,
  consumePendingWorkbenchJump,
  type ToolJumpTarget,
} from "../../lib/toolJumpTarget";
import type { RemoteSessionInfo } from "../../lib/remoteApi";
import { findReconnectTarget } from "../../lib/sshReconnect";
import { useRemoteTargets } from "../remote/useRemoteTargets";
import { useDockController } from "./useDockController";
import { useOverviewData } from "./useOverviewData";
import { OverviewHeader } from "./OverviewHeader";
import { OverviewTable } from "./OverviewTable";
import { OverviewCards } from "./OverviewCards";
import type { OverviewView } from "../../lib/overviewView";
import { OverviewFooter } from "./OverviewFooter";
import { OverviewActivity } from "./OverviewActivity";
import { RowContextMenu } from "./RowContextMenu";
import { useRemoteTargetActions } from "./useRemoteTargetActions";
import { useRowActions } from "./useRowActions";
import { useBatchRuns } from "./useBatchRuns";
import { useRemotePings } from "./useRemotePings";

import { Alert } from "../../components/ui/alert";

// 工作台与确认弹窗按需加载：首屏只渲染会话列表，打开会话后再拉取终端 / 桌面等重依赖。
const Workbench = lazy(() =>
  import("../../components/workbench/Workbench").then((m) => ({ default: m.Workbench })),
);
const KillSessionDialog = lazy(() =>
  import("../../components/KillSessionDialog").then((m) => ({ default: m.KillSessionDialog })),
);
const UninstallSessionDialog = lazy(() =>
  import("../../components/UninstallSessionDialog").then((m) => ({ default: m.UninstallSessionDialog })),
);
const PersistAgentDialog = lazy(() =>
  import("../../components/PersistAgentDialog").then((m) => ({ default: m.PersistAgentDialog })),
);
const OverviewDialogs = lazy(() =>
  import("./OverviewDialogs").then((m) => ({ default: m.OverviewDialogs })),
);
export interface OverviewProps {
  /** 屏幕流 UDP 地址：内嵌桌面页需要它才知道往哪里订阅画面 */
  screenUdpEndpoint?: ScreenUdpEndpoint;
  /** 展示形态：列表表格（默认）或主机卡片 */
  view?: OverviewView;
}

/** 会话总览页。 */
export function Overview({ screenUdpEndpoint, view = "list" }: OverviewProps) {
  // 筛选与排序合并成一个对象，改动时整体替换以触发派生值重算。
  const [filter, setFilter] = useState<FilterState>(INITIAL_FILTER);
  // 当前选中会话 ID（行高亮）
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 浮动活动窗口是否可见：默认关闭，只有右键「主机详情」才打开
  const [activityVisible, setActivityVisible] = useState(false);
  // 右键点中的远程目标 id；null 表示按当前 Agent 高亮行展示
  const [detailTargetId, setDetailTargetId] = useState<number | null>(null);
  // 真实会话数据：sessions 是最近一次成功快照，error 非空时仍保留旧快照。
  const { sessions, error, loading, refresh } = useSessions();
  // 远程目标：与 Agent 会话共用一张表，切换页签不重复读库
  const remote = useRemoteTargets();

  // 全局 Toast：批量结果、远程连接与表单保存共用一套三色提示
  const showToast = useToast();

  // 远程目标的连接 / 保存 / 删除统一收口到 hook（Toast 出口一并注入）
  // 缺凭据时把目标回灌编辑弹窗：闭包延迟执行，避开 const 自引用
  const remoteActions = useRemoteTargetActions(remote, showToast, (target) =>
    remoteActions.setForm({ mode: "edit", target }),
  );

  // 会话坞状态（打开 / 全屏 / 落点页签 / 已连接目标）统一收口到 hook。
  const dock = useDockController({ connect: remoteActions.handleConnect });
  // 工作台首次打开后才挂载（懒加载）；之后保持挂载仅切 display，避免终端重连丢上下文。
  const [dockEverOpened, setDockEverOpened] = useState(dock.open);
  useEffect(() => {
    if (dock.open) setDockEverOpened(true);
  }, [dock.open]);
  const [reconnectingSessionId, setReconnectingSessionId] = useState<number | null>(null);

  // SSH 断线一键重连（WP-3.2）：复用对应 targetId 重建会话并交由工作台平滑接管旧标签。
  const handleReconnectSession = useCallback(
    async (session: RemoteSessionInfo): Promise<number | null> => {
      const target = findReconnectTarget(session, remote.targets);
      if (!target) {
        showToast("未找到对应的远程目标配置，请在主机列表中重新连接", "warn");
        return null;
      }
      setReconnectingSessionId(session.sessionId);
      let createdId: number | null = null;
      try {
        await remoteActions.handleConnect(target, (nextSessionId) => {
          createdId = nextSessionId;
          dock.focusRemoteSession(nextSessionId);
        });
      } finally {
        setReconnectingSessionId(null);
      }
      return createdId;
    },
    [dock, remote.targets, remoteActions, showToast],
  );

  // 响应 AI ToolTrail「切到会话」跳转请求（支持跨路由暂存消费，WP-2.2）。
  const applyWorkbenchJump = useCallback(
    (target: ToolJumpTarget) => {
      if (target.kind === "session") {
        dock.focusRemoteSession(target.sessionId);
        return;
      }
      const matched = sessions.find((row) => row.id.toLowerCase() === target.agentId.toLowerCase());
      dock.openAgent(matched?.id ?? target.agentId, matched?.host ?? target.agentId, "terminal");
    },
    [dock, sessions],
  );

  useEffect(() => {
    const pending = consumePendingWorkbenchJump();
    if (pending !== null) applyWorkbenchJump(pending);
    const onJump = (event: Event) => {
      const detail = (event as CustomEvent<ToolJumpTarget>).detail;
      if (!detail) return;
      // 同步清掉暂存，避免同一跳转在重挂载时被消费两次。
      consumePendingWorkbenchJump();
      applyWorkbenchJump(detail);
    };
    window.addEventListener(WORKBENCH_FOCUS_EVENT, onJump);
    return () => window.removeEventListener(WORKBENCH_FOCUS_EVENT, onJump);
  }, [applyWorkbenchJump]);

  // 页签计数、统一行集、空态内容全部由派生层现算，本文件不再持有中间变量。
  const data = useOverviewData({
    sessions,
    targets: remote.targets,
    filter,
    setFilter,
    loading,
    error,
    refresh,
    // 空表时的「新建会话」与表头按钮同一个入口，默认落 SSH 表单
    onCreateRemote: () => openCreate("ssh"),
  });
  const { tabs, onlineCount, rowSet, isEmpty, emptyState } = data;

  // 客户端分页只作用于 Agent 会话；远程目标固定排在会话之后、完整展示
  const pager = useClientPager(rowSet.agents);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 搜索 / 筛选 / 排序变化后回到第一页，避免停在旧页码看到空表
  useEffect(() => {
    // 依赖里带上 resetPage 而不是省略，防止 hook 内部实现更换后闭包到旧函数。
    resetPage();
  }, [filter, resetPage]);

  // 批量选择：Agent 页行 + 远程目标行共用一套选区，Shift 区间可以跨两类行连续。
  // 远程目标键加 remote- 前缀，避免与数字会话 id 撞车（与 RemoteTargetRow 保持一致）。
  const visibleKeys = useMemo(
    () => [...paged.map((row) => row.id), ...rowSet.targets.map((target) => `remote-${target.id}`)],
    [paged, rowSet.targets],
  );
  const selection = useBatchSelection(visibleKeys);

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

  /** 新建会话：默认 SSH，弹窗里的协议分段可切到 RDP。 */
  const openCreate = useCallback(
    (protocol: RemoteProtocol = "ssh") => {
      remoteActions.setForm({ mode: "create", protocol });
    },
    [remoteActions],
  );

  // 右键菜单 + 结束 / 卸载弹窗：菜单项到具体动作的分发全在 useRowActions。
  const rowActions = useRowActions({
    selection,
    showToast,
    refresh,
    handlers: {
      onOpenAgent: (row, sub) => dock.openAgent(row.id, row.host, sub),
      onConnect: dock.openTarget,
      onEdit: (target) => remoteActions.setForm({ mode: "edit", target }),
      onDelete: (target) => remoteActions.setDeleteTarget(target),
      // 右键「主机详情」：Agent 行先同步高亮再开面板；远程目标按 id 定位
      onShowDetail: (row) => {
        setSelectedId(row.id);
        setDetailTargetId(null);
        setActivityVisible(true);
      },
      onShowRemoteDetail: (target) => {
        setDetailTargetId(target.id);
        setActivityVisible(true);
      },
    },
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

  const canResumeDock = !dock.open && (dock.agentTabs.length > 0 || dock.connectedTargetId !== null);
  // 远程目标 TCP 延迟：仅在列表可见且存在远程目标时后台定时探测
  const pings = useRemotePings(!dock.open && view === "list", rowSet.targets.length);
  const openAgentTerminal = useCallback(
    (row: (typeof sessions)[number]) => dock.openAgent(row.id, row.host, "terminal"),
    [dock],
  );

  return (
    <section className="panel sessions" id="sessionsPanel" aria-label="会话与远程目标">
      {/* 工作台覆盖态下隐藏列表头（省出 53px 垂直空间），由工作台左上角「列表」按钮随时返回 */}
      {!dock.open ? (
        <OverviewHeader
          filter={filter}
          setFilter={setFilter}
          tabs={tabs}
          onlineCount={onlineCount}
          switchTab={switchTab}
          onCreateRemote={() => openCreate("ssh")}
          onResumeDock={canResumeDock ? dock.showDock : undefined}
        />
      ) : null}

      <div
        className={cn(
          "relative flex-1 min-h-0 grid grid-cols-1",
          dock.open && dock.full && "fixed top-[var(--titlebar-h)] bottom-[var(--statusbar-h)] left-0 right-0 z-[75] grid-rows-1 bg-surface",
        )}
      >
        <div className={cn("relative min-w-0 min-h-0 flex flex-col", dock.open && dock.full && "hidden")}>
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
            <Alert role="alert">
              <span>读取远程目标失败：{remote.error}</span>
            </Alert>
          ) : null}

          {/* 列表 / 卡片两种视图共用同一套筛选、分页、选区与右键菜单 */}
          {view === "cards" ? (
            <OverviewCards
              paged={paged}
              targets={rowSet.targets}
              selection={selection}
              selectedId={selectedId}
              onOpenAgent={openAgentTerminal}
              onConnectRemote={dock.connectTerminal}
              connectingId={remoteActions.connectingId}
              error={error}
              emptyState={emptyState}
              isEmpty={isEmpty}
              onContextRow={rowActions.openAgent}
              onContextRemote={rowActions.openRemote}
              refreshToken={dock.open ? "dock" : "closed"}
              active={!dock.open}
            />
          ) : (
            <OverviewTable
              filter={filter}
              toggleSort={toggleSort}
              selection={selection}
              paged={paged}
              targets={rowSet.targets}
              pings={pings}
              selectedId={selectedId}
              onOpenAgent={openAgentTerminal}
              onConnectRemote={dock.connectTerminal}
              connectingId={remoteActions.connectingId}
              error={error}
              emptyState={emptyState}
              isEmpty={isEmpty}
              onContextRow={rowActions.openAgent}
              onContextRemote={rowActions.openRemote}
            />
          )}

          {/* 面板脚承担分页：汇总数含远程目标行，分页仍只对 Agent 会话生效 */}
          <OverviewFooter
            isEmpty={isEmpty}
            emptyFoot={emptyState.foot}
            visibleCount={rowSet.agents.length + rowSet.targets.length}
            totalCount={sessions.length + rowSet.targets.length}
            agentCount={rowSet.agents.length}
            pager={pager}
            loading={loading}
          />

          {/* 活动窗口：左键选中行的主机详情 + 快捷动作，高度可拖、可折叠；传全量 targets 防筛选隐藏置顶目标（W18） */}
          <OverviewActivity
            visible={activityVisible}
            onClose={() => setActivityVisible(false)}
            detailTargetId={detailTargetId}
            pickedRows={pickedRows}
            targets={remote.targets}
            selected={selection.selected}
            selectedId={selectedId}
            connectedTargetId={dock.connectedTargetId}
            onEditRemote={(target) => remoteActions.setForm({ mode: "edit", target })}
            onDeleteRemote={remoteActions.setDeleteTarget}
            onPersist={rowActions.setPersistTarget}
            onKill={rowActions.setKillTarget}
            onUninstall={rowActions.setUninstallTarget}
          />
        </div>

        {/* 会话坞：首次连接前不占位；display 切换而不是卸载，避免终端重连丢上下文 */}
        <div className="absolute inset-0 z-[5] min-w-0 min-h-0 flex-col bg-surface" style={{ display: dock.open ? "flex" : "none" }}>
          {dockEverOpened ? (
            <Suspense fallback={null}>
              <Workbench
                active={dock.open}
                sessionId={dock.sessionId}
                onConsumed={dock.consumePreferred}
                connecting={remoteActions.connectingId !== null}
                fullscreen={dock.full}
                onToggleFullscreen={dock.toggleFull}
                initialTab={dock.tab}
                agentTabs={dock.agentTabs}
                agentTab={dock.agentTab}
                agentSub={dock.agentSub}
                onSelectAgentTab={dock.selectAgentTab}
                onSelectSessionTab={dock.selectSessionTab}
                onCloseAgentTab={dock.closeAgent}
                onAgentSubTabChange={dock.selectAgentSub}
                screenUdpEndpoint={screenUdpEndpoint}
                onHideDock={dock.hideDock}
                onCloseDock={dock.closeDock}
                reconnectingSessionId={reconnectingSessionId}
                onReconnectSession={handleReconnectSession}
              />
            </Suspense>
          ) : null}
        </div>
      </div>

      {/* 行右键菜单：portal 到 body，坐标来自触发事件 */}
      <RowContextMenu
        x={rowActions.menu?.x ?? 0}
        y={rowActions.menu?.y ?? 0}
        items={rowActions.items}
        onSelect={rowActions.select}
        onClose={rowActions.close}
      />

      <Suspense fallback={null}>
        {/* 结束会话确认 */}
        {rowActions.killTarget ? (
          <KillSessionDialog
            row={rowActions.killTarget}
            killing={rowActions.killing}
            onClose={() => rowActions.setKillTarget(null)}
            onConfirm={(force) => void rowActions.confirmKill(force)}
          />
        ) : null}

        {/* 卸载 Agent 确认：按家族给出模式说明 */}
        {rowActions.uninstallTarget ? (
          <UninstallSessionDialog
            row={rowActions.uninstallTarget}
            uninstalling={rowActions.uninstalling}
            onClose={() => rowActions.setUninstallTarget(null)}
            onConfirm={(mode) => void rowActions.confirmUninstall(mode)}
          />
        ) : null}

        {/* 自启 / 持久化管理弹窗：Specter 7 种 / Phantom 3 种 */}
        {rowActions.persistTarget ? (
          <PersistAgentDialog
            row={rowActions.persistTarget}
            onClose={() => rowActions.setPersistTarget(null)}
            onResult={(message, tone) => {
              showToast(message, tone);
              if (tone === "success") refresh();
            }}
          />
        ) : null}

        {/* 批量结束 / 批量卸载 / 远程目标表单与删除 */}
        <OverviewDialogs
          batch={batch}
          pickedRows={pickedRows}
          pickedActive={pickedActive}
          pickedSleep={pickedSleep}
          defaultMode={defaultBatchMode}
          pickedUninstallable={pickedUninstallable}
          pickedUninstallSkipped={pickedUninstallSkipped}
          remoteActions={remoteActions}
        />
      </Suspense>
    </section>
  );
}
