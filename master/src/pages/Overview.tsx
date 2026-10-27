// 首页：会话总览。逐段对照 pic/index.html 原型 main.content 复刻。
// 结构要点（原型 body 第 108-307 行）：
//   main.main → div.content → section.sessions（单一面板铺满，无统计带、无页头）
//   sessions = panel-head(页签+筛选+搜索) + table-wrap(表格/空态) + panel-foot(汇总+图例)
// 数据全部来自 teamserver REST；加载失败时显示错误空态，不使用演示数据。
import { useEffect, useMemo, useRef, useState, type ReactElement } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import { formatRelative } from "../lib/sessionMapper";
import { useSessions } from "../lib/useSessions";
import {
  INITIAL_FILTER,
  onlineScope,
  selectSessions,
  tabCounts,
  type FilterState,
  type OsTab,
  type SortKey,
} from "../lib/sessionFilter";
import { IconInbox, IconSearch, IconSortArrow, IconWarning } from "../components/icons";
import { FilterMenu, SessionRow } from "../components/SessionPanel";
import { BatchSessionBar } from "../components/BatchSessionBar";
import { BatchSessionDialog } from "../components/BatchSessionDialog";
import { BatchUninstallDialog } from "../components/BatchUninstallDialog";
import { useBatchSelection } from "../lib/useBatchSelection";
import {
  batchDeleteAgents,
  batchResultMessage,
  summarizeBatchResults,
  type BatchDeleteMode,
} from "../lib/batchAgentActions";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  batchUninstallAgents,
  batchUninstallMessage,
  canUninstallSession,
  summarizeBatchUninstallResults,
  type UninstallMode,
  type UninstallTarget,
} from "../lib/uninstallAgent";
import { useToast } from "../components/ui/toast";
import { Pager } from "../components/Pager";
import { useClientPager } from "../lib/useClientPager";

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

/** 监听器筛选项的固定首项：all 表示不限。 */
const LISTENER_OPTIONS_BASE = ["all"];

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

/** 权限筛选项：原型固定 4 项。 */
const PERM_OPTIONS = ["all", "SYSTEM", "管理员", "标准用户"];

/** 面板脚汇总文案：原型格式「显示 N 个会话 · 共 M 个」。 */
function footText(visible: number, total: number): string {
  return "显示 " + visible + " 个会话 · 共 " + total + " 个";
}

/** 把同步时间戳转成相对时间文案；时钟回拨时按 0 秒处理。 */
function relativeSyncText(lastSyncedAt: number): string {
  const seconds = Math.max(0, Math.floor((Date.now() - lastSyncedAt) / 1000));
  return formatRelative(seconds);
}

/** 表头 aria-sort 取值：原型按当前排序状态回填。 */
function ariaSort(key: SortKey, state: FilterState): "ascending" | "descending" | "none" {
  if (state.sortKey !== key) return "none";
  return state.sortDir === 1 ? "ascending" : "descending";
}

/** 错误摘要最大字符数：空态说明保持一行可读，完整错误通过 title 提示查看。 */
const ERROR_SUMMARY_MAX_CHARS = 96;

/** 压缩空白并截断错误信息，避免长 URL 或 JSON 撑破空态布局。 */
function summarizeError(message: string): string {
  const normalized = message.replace(/\s+/g, " ").trim();
  return normalized.length > ERROR_SUMMARY_MAX_CHARS
    ? normalized.slice(0, ERROR_SUMMARY_MAX_CHARS) + "…"
    : normalized;
}

/** 空态内容：按加载中 / 连接失败 / 无会话 / 筛选无结果四种情况分别展示。 */
interface EmptyStateView {
  /** 空态图标 */
  icon: ReactElement;
  /** 主标题 */
  title: string;
  /** 说明文案 */
  detail: string;
  /** 可选操作按钮 */
  action: ReactElement | null;
  /** 面板脚左侧摘要 */
  foot: string;
  /** 是否使用错误语义配色 */
  isError: boolean;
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
  // 真实会话数据：来自 teamserver REST，失败时只显示错误空态
  const { sessions, error, loading, lastSyncedAt, refresh } = useSessions();
  // 搜索框 DOM 引用：Ctrl+K 聚焦用
  const searchRef = useRef<HTMLInputElement>(null);

  // 页签计数：跟随「仅在线」开关裁剪，保证计数与表格行数口径一致
  const counts = useMemo(
    () => tabCounts(onlineScope(sessions, filter.onlineOnly)),
    [filter.onlineOnly, sessions],
  );

  // 在线会话数量：开关右侧的实时数字
  const onlineCount = useMemo(
    () => sessions.filter((row) => row.status === "active").length,
    [sessions],
  );

  // 可见会话：筛选 + 排序后的结果
  const visible = useMemo(() => selectSessions(sessions, filter), [filter, sessions]);

  // 客户端分页：全量筛选结果在前端切片，分页条放在表格后面的面板脚里
  const pager = useClientPager(visible);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 搜索 / 筛选 / 排序变化后回到第一页，避免停在旧页码看到空表
  useEffect(() => {
    resetPage();
  }, [filter, resetPage]);

  // 批量选择：与文件传输页共用 Ctrl 单击 / Shift 区间选规则。
  // 可见键取「当前页」，全选与 Shift 区间都只作用于这一页，避免勾到看不见的会话。
  const visibleKeys = useMemo(() => paged.map((row) => row.id), [paged]);
  const selection = useBatchSelection(visibleKeys);

  // 表头全选框引用：部分选中时显示 indeterminate（原生 checkbox 只能这样设置）
  const selectAllRef = useRef<HTMLInputElement>(null);
  // 批量确认弹窗是否打开
  const [batchOpen, setBatchOpen] = useState(false);
  // 批量请求是否进行中
  const [batchRunning, setBatchRunning] = useState(false);
  // 批量进度；null 表示尚未开始
  const [batchProgress, setBatchProgress] = useState<{ done: number; total: number } | null>(null);
  // 批量卸载确认弹窗是否打开
  const [batchUninstallOpen, setBatchUninstallOpen] = useState(false);
  // 批量卸载请求是否进行中
  const [batchUninstallRunning, setBatchUninstallRunning] = useState(false);
  // 批量卸载进度；null 表示尚未开始
  const [batchUninstallProgress, setBatchUninstallProgress] = useState<{
    done: number;
    total: number;
  } | null>(null);
  // 全局 Toast：批量结果按成功 / 部分失败 / 全失败三色提示
  const showToast = useToast();

  // 表头全选态：当前页全部勾选才算全选，部分勾选显示为 indeterminate
  const allVisibleSelected =
    paged.length > 0 && paged.every((row) => selection.selected.has(row.id));
  const someVisibleSelected =
    !allVisibleSelected && paged.some((row) => selection.selected.has(row.id));

  useEffect(() => {
    if (selectAllRef.current) {
      selectAllRef.current.indeterminate = someVisibleSelected;
    }
  }, [someVisibleSelected]);

  // 选中的真实会话；筛选变化后 hook 会自动剔除不可见项
  const pickedRows = useMemo(
    () => sessions.filter((row) => selection.selected.has(row.id)),
    [selection.selected, sessions],
  );
  const pickedActive = pickedRows.filter((row) => row.status === "active").length;
  const pickedSleep = pickedRows.length - pickedActive;
  // 批量卸载对四类家族都开放；休眠会话在弹窗里明确标为跳过
  const pickedUninstallable = pickedRows.filter(canUninstallSession);
  const pickedUninstallSkipped = pickedRows.length - pickedUninstallable.length;
  // 全是离线记录时默认「仅删除记录」：对收不到命令的 agent 做优雅结束只会白等
  const defaultBatchMode: BatchDeleteMode =
    pickedRows.length > 0 && pickedActive === 0 ? "deregister" : "graceful";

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

  // 监听器筛选项：从真实数据里去重，避免出现当前环境不存在的监听器名
  const listenerOptions = useMemo(
    () =>
      sessions.length > 0
        ? LISTENER_OPTIONS_BASE.concat(Array.from(new Set(sessions.map((r) => r.listener))))
        : LISTENER_OPTIONS_BASE,
    [sessions],
  );

  // 表格区是否显示空态：加载中、没有任何会话、筛选后为空都算空态
  const isEmpty = loading || sessions.length === 0 || visible.length === 0;

  // 空态文案与操作：按优先级从「加载中」到「筛选无结果」逐层判断
  const emptyState: EmptyStateView = (() => {
    if (loading) {
      return {
        icon: <IconInbox className="i-20" />,
        title: "正在连接 teamserver",
        detail: "正在读取真实会话数据，请稍候。",
        action: null,
        foot: "正在同步…",
        isError: false,
      };
    }
    if (error && sessions.length === 0) {
      return {
        icon: <IconWarning className="i-20" />,
        title: "无法加载会话",
        detail: "请检查连接配置后重试：" + summarizeError(error),
        action: (
          <button className="btn btn-soft" onClick={() => void refresh()}>
            重试
          </button>
        ),
        foot: "同步失败",
        isError: true,
      };
    }
    if (sessions.length === 0) {
      return {
        icon: <IconInbox className="i-20" />,
        title: "暂无会话",
        detail: "等待 agent 回连；列表每 3 秒自动刷新。",
        // 列表每 3 秒自动轮询，不再提供手动刷新入口
        action: null,
        foot: "暂无会话",
        isError: false,
      };
    }
    if (filter.onlineOnly && onlineCount === 0) {
      return {
        icon: <IconInbox className="i-20" />,
        title: "暂无在线会话",
        detail: "当前没有 agent 在线，历史会话 " + sessions.length + " 条已隐藏。",
        action: (
          <button
            className="btn btn-soft"
            onClick={() => setFilter((prev) => ({ ...prev, onlineOnly: false }))}
          >
            显示历史会话
          </button>
        ),
        foot: "暂无在线会话",
        isError: false,
      };
    }
    return {
      icon: <IconInbox className="i-20" />,
      title: "没有匹配的会话",
      detail: "调整筛选条件或搜索关键词后重试。",
      action: (
        <button className="btn btn-soft" onClick={() => setFilter(INITIAL_FILTER)}>
          清除筛选
        </button>
      ),
      foot: "没有匹配的会话",
      isError: false,
    };
  })();

  // 打开某行详情
  const openRow = (row: SessionRecord) => {
    setSelectedId(row.id);
    onOpenDrawer(row);
  };

  // 面板脚同步文案：加载中 / 失败 / 相对时间三态
  const syncText = loading
    ? "正在同步…"
    : error
      ? "同步失败"
      : lastSyncedAt
        ? "最后同步 " + relativeSyncText(lastSyncedAt)
        : "尚未同步";

  // 确认批量处理：逐条调用 teamserver 单会话接口，最多 4 路并发
  const runBatch = async (mode: BatchDeleteMode) => {
    if (batchRunning) return;
    const ids = Array.from(selection.selected);
    if (ids.length === 0) return;

    setBatchRunning(true);
    setBatchProgress({ done: 0, total: ids.length });
    try {
      const results = await batchDeleteAgents(ids, mode, (done, total) => {
        setBatchProgress({ done, total });
      });
      const summary = summarizeBatchResults(results);
      showToast(batchResultMessage(mode, summary), summary.tone);
      // 只保留失败项：用户可以换个模式直接重试，不用重新勾选
      selection.retainOnly(new Set(summary.failedIds));
      setBatchOpen(false);
      await refresh();
    } catch (error) {
      // 逐条请求已在 batchDeleteAgentsWith 内捕获；这里兜底整体异常（如 Tauri 通道不可用）
      showToast("批量处理失败：" + summarizeError(String(error)), "error");
    } finally {
      setBatchRunning(false);
      setBatchProgress(null);
    }
  };

  /**
   * 确认批量卸载：对每条在线会话按家族分派。
   *
   * Specter / Phantom / Archon 下发 3010；Demon 先结束后移除记录。
   * 休眠会话一律跳过，并在 Toast 里报告跳过数量，避免操作员以为
   * 所有选中项都被执行了。
   */
  const runBatchUninstall = async (mode: UninstallMode) => {
    if (batchUninstallRunning) return;
    const targets: UninstallTarget[] = pickedUninstallable.map((row) => ({
      id: row.id,
      agent: row.agent,
      status: row.status,
    }));
    if (targets.length === 0) return;

    setBatchUninstallRunning(true);
    setBatchUninstallProgress({ done: 0, total: targets.length });
    try {
      const results = await batchUninstallAgents(
        targets,
        mode,
        DEFAULT_UNINSTALL_DELAY_SECONDS,
        (done, total) => setBatchUninstallProgress({ done, total }),
      );
      const summary = summarizeBatchUninstallResults(results);
      showToast(batchUninstallMessage(summary, pickedUninstallSkipped), summary.tone);
      // 只保留失败项；成功的会话会随 Agent 退出在下一轮刷新里变为离线
      selection.retainOnly(new Set(summary.failedIds));
      setBatchUninstallOpen(false);
      await refresh();
    } catch (error) {
      // 逐条请求已在 batchUninstallAgentsWith 内捕获；这里兜底整体异常
      showToast("批量卸载失败：" + summarizeError(String(error)), "error");
    } finally {
      setBatchUninstallRunning(false);
      setBatchUninstallProgress(null);
    }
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
                {tab.label}<span className="seg-count">{counts[tab.key]}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="tools">
          {/* 仅在线开关：默认打开；关闭后把历史会话一并列出 */}
          <button
            type="button"
            role="switch"
            aria-checked={filter.onlineOnly}
            className={filter.onlineOnly ? "online-switch is-on" : "online-switch"}
            onClick={() => setFilter((prev) => ({ ...prev, onlineOnly: !prev.onlineOnly }))}
            title="默认只显示在线会话；关闭后显示历史记录"
          >
            <span className="online-track" aria-hidden="true">
              <span className="online-knob" />
            </span>
            <span>仅在线</span>
            <span className="online-count">{onlineCount}</span>
          </button>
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

      {/* 批量工具条：有勾选时才出现，避免常态占用表格高度 */}
      {pickedRows.length > 0 ? (
        <BatchSessionBar
          count={pickedRows.length}
          running={batchRunning || batchUninstallRunning}
          onClear={selection.clear}
          onOpen={() => setBatchOpen(true)}
          onOpenUninstall={() => setBatchUninstallOpen(true)}
        />
      ) : null}

      {/* 表格区：空态与表格互斥显示（原型 .table-wrap.is-empty 切换） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"} id="tableWrap">
        <table className="session-table" id="sessionTable">
          <thead>
            <tr>
              {HEADER_COLUMNS.map((col) => {
                // 静态列只渲染标题
                if (col.kind === "static") {
                  return (
                    <th key={col.cssClass} className={col.cssClass}>
                      {col.label}
                    </th>
                  );
                }
                const sortButton = (
                  <button
                    className={filter.sortKey === col.key ? "th-sort is-sorted" : "th-sort"}
                    onClick={() => toggleSort(col.key)}
                  >
                    {col.label}
                    <IconSortArrow className="i-12 sort-ico" />
                  </button>
                );
                // 第一列内嵌全选框：不新增表格列，避免固定列宽整体重算
                if (col.key === "id") {
                  return (
                    <th key={col.key} className={col.cssClass} aria-sort={ariaSort(col.key, filter)}>
                      <div className="th-id-wrap">
                        <input
                          ref={selectAllRef}
                          type="checkbox"
                          className="row-check"
                          checked={allVisibleSelected}
                          aria-label="全选当前列表"
                          onChange={selection.toggleAll}
                        />
                        {sortButton}
                      </div>
                    </th>
                  );
                }
                return (
                  <th key={col.key} className={col.cssClass} aria-sort={ariaSort(col.key, filter)}>
                    {sortButton}
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody>
            {paged.map((row) => (
              <SessionRow
                key={row.id}
                row={row}
                selected={row.id === selectedId}
                checked={selection.selected.has(row.id)}
                onOpen={openRow}
                onSelect={selection.toggleRow}
              />
            ))}
          </tbody>
        </table>

        {/* 空态：加载中 / 连接失败 / 暂无会话 / 筛选无结果 */}
        <div className={emptyState.isError ? "empty is-error" : "empty"} role="status">
          <div className="empty-icon">{emptyState.icon}</div>
          <h3>{emptyState.title}</h3>
          <p title={error ?? undefined}>{emptyState.detail}</p>
          {emptyState.action}
        </div>
      </div>

      {/* 面板脚：汇总数 + 状态图例 + 最后同步 + 分页；分页固定在表格之后 */}
      <footer className="panel-foot">
        <span>{isEmpty ? emptyState.foot : footText(visible.length, sessions.length)}</span>
        <div className="foot-meta">
          <span className="legend-item is-active"><i className="legend-dot" aria-hidden="true" />活跃</span>
          <span className="legend-item is-sleep"><i className="legend-dot is-sleep" aria-hidden="true" />休眠</span>
          <span className="foot-sep" aria-hidden="true" />
          <span>{syncText}</span>
          <Pager
            total={visible.length}
            limit={pager.limit}
            offset={pager.offset}
            disabled={loading}
            onOffsetChange={pager.setOffset}
            onLimitChange={pager.setLimit}
          />
        </div>
      </footer>

      {/* 批量确认弹窗：只在打开时挂载，模式默认值随选区在线情况变化 */}
      {batchOpen ? (
        <BatchSessionDialog
          selectedCount={pickedRows.length}
          activeCount={pickedActive}
          sleepCount={pickedSleep}
          defaultMode={defaultBatchMode}
          running={batchRunning}
          progress={batchProgress}
          onClose={() => setBatchOpen(false)}
          onConfirm={(mode) => void runBatch(mode)}
        />
      ) : null}

      {/* 批量卸载弹窗：按家族分派，休眠项在弹窗内标为跳过 */}
      {batchUninstallOpen ? (
        <BatchUninstallDialog
          selectedCount={pickedRows.length}
          readyCount={pickedUninstallable.length}
          skippedCount={pickedUninstallSkipped}
          families={Array.from(new Set(pickedUninstallable.map((row) => row.agent)))}
          running={batchUninstallRunning}
          progress={batchUninstallProgress}
          onClose={() => setBatchUninstallOpen(false)}
          onConfirm={(mode) => void runBatchUninstall(mode)}
        />
      ) : null}
    </section>
  );
}
