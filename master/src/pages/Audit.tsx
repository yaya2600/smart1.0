// 审计页：真实审计日志 + 操作员会话活动，双页签、筛选、分页、详情与管理员清理入口。
//
// 数据全部来自 teamserver `/api/v1/audit` 与 `/api/v1/session-activity`，页面不生成假数据。
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useEffect, useMemo, useState } from "react";
import {
  AuditDetailDrawer,
  type AuditDetailSelection,
} from "../components/AuditDetailDrawer";
import { AuditLogRow, SessionActivityRow } from "../components/AuditRow";
import { AuditPurgeDialog } from "../components/AuditPurgeDialog";
import { Pager } from "../components/Pager";
import { IconInbox, IconList, IconRadar, IconSearch, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  auditErrorMessage,
  checkAdminAccess,
  purgeAudit,
} from "../lib/auditActions";
import {
  AUDIT_ACTION_SUGGESTIONS,
  SESSION_ACTIVITY_OPTIONS,
  sessionActivityLabel,
} from "../lib/auditFormat";
import type { AuditResultStatus } from "../lib/auditTypes";
import { formatClock } from "../lib/listenerFormat";
import { useAuditLog, useSessionActivity } from "../lib/useAudit";

/** 默认每页条数；审计写入频繁，50 条一屏比 20 条更实用。 */
const DEFAULT_PAGE_SIZE = 50;

/** 输入防抖时长，单位毫秒；避免每敲一个字符就发一次请求。 */
const FILTER_DEBOUNCE_MS = 320;

/** 视图页签：审计日志与会话活动。 */
type ViewTab = "audit" | "activity";

/** 结果筛选值；空字符串表示全部。 */
type ResultFilter = "" | AuditResultStatus;

/** 页签定义：顺序即 segmented 中按钮顺序。 */
const VIEW_TABS: { key: ViewTab; label: string }[] = [
  { key: "audit", label: "审计日志" },
  { key: "activity", label: "会话活动" },
];

/** 结果筛选选项。 */
const RESULT_OPTIONS: { value: ResultFilter; label: string }[] = [
  { value: "", label: "全部结果" },
  { value: "success", label: "成功" },
  { value: "failure", label: "失败" },
];

/** 审计日志表头：顺序必须与 AuditLogRow 的 <td> 顺序严格一致。 */
const AUDIT_HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-time", label: "时间" },
  { className: "col-actor", label: "操作员" },
  { className: "col-action", label: "动作" },
  { className: "col-target", label: "对象" },
  { className: "col-result", label: "结果" },
  { className: "col-command", label: "命令" },
];

/** 会话活动表头：顺序必须与 SessionActivityRow 的 <td> 顺序严格一致。 */
const ACTIVITY_HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-time", label: "时间" },
  { className: "col-operator", label: "操作员" },
  { className: "col-activity", label: "活动" },
  { className: "col-result", label: "结果" },
  { className: "col-params", label: "参数" },
];

export function Audit() {
  // 当前页签
  const [tab, setTab] = useState<ViewTab>("audit");

  // 输入框草稿值；防抖后才写入真正生效的筛选条件
  const [draftActor, setDraftActor] = useState("");
  const [draftAction, setDraftAction] = useState("");
  const [draftStatus, setDraftStatus] = useState<ResultFilter>("");
  const [draftOperator, setDraftOperator] = useState("");
  const [draftActivity, setDraftActivity] = useState("");

  // 已生效的筛选条件
  const [actor, setActor] = useState("");
  const [action, setAction] = useState("");
  const [status, setStatus] = useState<ResultFilter>("");
  const [operator, setOperator] = useState("");
  const [activity, setActivity] = useState("");

  // 分页状态：两个页签共用一个 offset，切换页签时回到第一页
  const [limit, setLimit] = useState(DEFAULT_PAGE_SIZE);
  const [offset, setOffset] = useState(0);

  // 详情抽屉当前记录；null 表示关闭
  const [detail, setDetail] = useState<AuditDetailSelection | null>(null);
  // 清理确认弹窗开关与提交状态
  const [purgeOpen, setPurgeOpen] = useState(false);
  const [purging, setPurging] = useState(false);
  // 当前 API Key 是否具备管理员权限；探测失败按不可用处理
  const [isAdmin, setIsAdmin] = useState(false);

  const toast = useToast();

  // 查询条件用 useMemo 保持引用稳定，避免 hook 每帧重新拉取。
  const auditQuery = useMemo(
    () => ({ actor, action, resultStatus: status, limit, offset }),
    [actor, action, status, limit, offset],
  );
  const activityQuery = useMemo(
    () => ({ operator, activity, limit, offset }),
    [operator, activity, limit, offset],
  );

  // 只有当前页签轮询；非当前页签保留旧数据但不发请求。
  const auditFeed = useAuditLog(auditQuery, tab === "audit");
  const activityFeed = useSessionActivity(activityQuery, tab === "activity");
  const activeFeed = tab === "audit" ? auditFeed : activityFeed;
  const { page, total, loading, refreshing, error, lastUpdated, refresh } = activeFeed;
  const activeItems = tab === "audit" ? auditFeed.items : activityFeed.items;

  // 输入防抖：停止输入 320ms 后再刷新列表，并回到第一页。
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setActor(draftActor.trim());
      setAction(draftAction.trim());
      setStatus(draftStatus);
      setOperator(draftOperator.trim());
      setActivity(draftActivity.trim());
      setOffset(0);
    }, FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [draftActor, draftAction, draftStatus, draftOperator, draftActivity]);

  // 切换页签回到第一页，并关闭上一页签的详情抽屉。
  useEffect(() => {
    setOffset(0);
    setDetail(null);
  }, [tab]);

  // 轮询后总数可能变小：把越界 offset 收回最后一页，避免空表格。
  useEffect(() => {
    if (page === null || page.total === 0 || offset < page.total) return;
    const lastOffset = Math.floor((page.total - 1) / limit) * limit;
    setOffset(Math.max(0, lastOffset));
  }, [page, offset, limit]);

  // 挂载时探测管理员权限：只有 Admin 才显示清理入口。
  useEffect(() => {
    let cancelled = false;
    checkAdminAccess()
      .then((allowed) => {
        if (!cancelled) setIsAdmin(allowed);
      })
      .catch(() => {
        // 网络错误或服务端异常时失败关闭：隐藏清理入口，不影响只读浏览。
        if (!cancelled) setIsAdmin(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // 首屏未返回 / 失败且无缓存 / 无数据，三种空态互斥。
  const errorOnly = error !== null && page === null;
  const isLoading = loading && page === null;
  const isEmpty = activeItems.length === 0;
  const showAlert = error !== null && page !== null;
  const hasFilter =
    tab === "audit"
      ? actor !== "" || action !== "" || status !== ""
      : operator !== "" || activity !== "";

  /** 清空当前页签的筛选条件，并立即回到第一页。 */
  const clearFilters = () => {
    if (tab === "audit") {
      setDraftActor("");
      setDraftAction("");
      setDraftStatus("");
      setActor("");
      setAction("");
      setStatus("");
    } else {
      setDraftOperator("");
      setDraftActivity("");
      setOperator("");
      setActivity("");
    }
    setOffset(0);
  };

  /** 清理成功：关闭弹窗、提示删除条数，并回到第一页重新读取。 */
  const handlePurge = async (days: number) => {
    setPurging(true);
    try {
      const result = await purgeAudit(days);
      setPurgeOpen(false);
      toast(
        result.deleted === 0
          ? "没有需要清理的审计记录"
          : `已清理 ${result.deleted} 条审计记录`,
        "success",
      );
      if (offset === 0) {
        void refresh();
      } else {
        setOffset(0);
      }
    } catch (err) {
      toast(auditErrorMessage(err), "error");
    } finally {
      setPurging(false);
    }
  };

  return (
    <section className="panel audit-panel" aria-label="审计日志" data-view={tab}>
      {/* 面板头：标题 + 双页签 + 筛选 + 同步时间/清理/刷新 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconList className="i-14" /> 审计日志
          </span>
          <div className="segmented" role="tablist" aria-label="审计视图">
            {VIEW_TABS.map((item) => (
              <button
                key={item.key}
                type="button"
                className={tab === item.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={tab === item.key}
                onClick={() => setTab(item.key)}
              >
                {item.label}
              </button>
            ))}
          </div>

          {tab === "audit" ? (
            <>
              <label className="search-box is-compact">
                <IconSearch className="i-14" />
                <input
                  value={draftActor}
                  placeholder="筛选操作员/主体"
                  aria-label="按执行主体筛选"
                  onChange={(event) => setDraftActor(event.target.value)}
                />
              </label>
              <label className="search-box is-compact">
                <IconSearch className="i-14" />
                <input
                  value={draftAction}
                  placeholder="筛选动作，如 agent.checkin"
                  aria-label="按动作筛选"
                  list="auditActionOptions"
                  onChange={(event) => setDraftAction(event.target.value)}
                />
              </label>
              <datalist id="auditActionOptions">
                {AUDIT_ACTION_SUGGESTIONS.map((item) => (
                  <option key={item} value={item} />
                ))}
              </datalist>
              <select
                className="audit-filter-select"
                value={draftStatus}
                aria-label="按结果筛选"
                onChange={(event) => setDraftStatus(event.target.value as ResultFilter)}
              >
                {RESULT_OPTIONS.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </>
          ) : (
            <>
              <label className="search-box is-compact">
                <IconSearch className="i-14" />
                <input
                  value={draftOperator}
                  placeholder="筛选操作员"
                  aria-label="按操作员筛选"
                  onChange={(event) => setDraftOperator(event.target.value)}
                />
              </label>
              <select
                className="audit-filter-select"
                value={draftActivity}
                aria-label="按活动类型筛选"
                onChange={(event) => setDraftActivity(event.target.value)}
              >
                <option value="">全部活动</option>
                {SESSION_ACTIVITY_OPTIONS.map((item) => (
                  <option key={item} value={item}>
                    {sessionActivityLabel(item)}
                  </option>
                ))}
              </select>
            </>
          )}
        </div>

        <div className="panel-actions">
          <span className="audit-sync">最后同步 {formatClock(lastUpdated)}</span>
          {hasFilter ? (
            <button type="button" className="btn btn-ghost" onClick={clearFilters}>
              清空筛选
            </button>
          ) : null}
          {isAdmin ? (
            <button type="button" className="btn btn-soft" onClick={() => setPurgeOpen(true)}>
              清理历史
            </button>
          ) : null}
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void refresh()}
            disabled={refreshing}
          >
            {refreshing ? "刷新中…" : "刷新"}
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <div className="audit-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <table
          className={
            tab === "audit"
              ? "session-table audit-table audit-log-table"
              : "session-table audit-table activity-table"
          }
        >
          <thead>
            <tr>
              {(tab === "audit" ? AUDIT_HEADER_COLUMNS : ACTIVITY_HEADER_COLUMNS).map(
                (column) => (
                  <th key={column.className} className={column.className}>
                    {column.label}
                  </th>
                ),
              )}
            </tr>
          </thead>
          <tbody>
            {tab === "audit"
              ? auditFeed.items.map((record) => (
                  <AuditLogRow
                    key={record.id}
                    record={record}
                    onOpen={(row) => setDetail({ kind: "audit", record: row })}
                  />
                ))
              : activityFeed.items.map((record) => (
                  <SessionActivityRow
                    key={record.id}
                    record={record}
                    onOpen={(row) => setDetail({ kind: "activity", record: row })}
                  />
                ))}
          </tbody>
        </table>

        {/* 空态：加载中 / 加载失败 / 无记录 / 筛选无结果 */}
        <div className="empty">
          <div className="empty-icon">
            {errorOnly ? (
              <IconWarning className="i-20" />
            ) : isLoading ? (
              <IconRadar className="i-20" />
            ) : (
              <IconInbox className="i-20" />
            )}
          </div>
          <h3>
            {errorOnly
              ? "无法加载审计记录"
              : isLoading
                ? "正在加载审计记录…"
                : hasFilter
                  ? "没有匹配的记录"
                  : tab === "audit"
                    ? "审计日志为空"
                    : "会话活动为空"}
          </h3>
          <p>
            {errorOnly
              ? error
              : isLoading
                ? "正在从 teamserver 读取真实审计记录。"
                : hasFilter
                  ? "当前筛选条件下没有记录，可调整关键词或清空筛选。"
                  : tab === "audit"
                    ? "teamserver 还没有写入审计记录。"
                    : "teamserver 还没有记录操作员会话活动。"}
          </p>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void refresh()}
            disabled={refreshing}
          >
            {errorOnly ? "重试" : "刷新"}
          </button>
        </div>
      </div>

      {/* 面板脚：条数 + 分页 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取审计记录…"
            : `显示 ${activeItems.length} 条 · 共 ${total} 条`}
        </span>
        <Pager
          total={total}
          limit={limit}
          offset={offset}
          disabled={refreshing}
          onOffsetChange={setOffset}
          onLimitChange={setLimit}
        />
      </footer>

      {/* 详情抽屉与清理确认弹窗 */}
      {detail !== null ? (
        <AuditDetailDrawer detail={detail} onClose={() => setDetail(null)} />
      ) : null}
      {purgeOpen ? (
        <AuditPurgeDialog
          purging={purging}
          onClose={() => setPurgeOpen(false)}
          onConfirm={(days) => void handlePurge(days)}
        />
      ) : null}
    </section>
  );
}