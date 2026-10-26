// AI 审批页：把 CLI 的 `ai approvals` 能力搬进 master，供人决策 MCP 写工具。
//
// 数据来自本机审批库（ai-core），不经过 teamserver。页面每 5 秒静默刷新一次，
// 从而让新产生的 Pending 记录尽快出现；所有决策仍由人点击完成。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApprovalDialog } from "../components/ApprovalDialog";
import { Pager } from "../components/Pager";
import { IconInbox, IconRadar, IconSearch, IconShield, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  approvalErrorInfo,
  approvalRiskLabel,
  approvalStatusLabel,
  isDecidable,
  listApprovals,
} from "../lib/aiApprovals";
import type { ApiApproval, ApprovalDecisionResult } from "../lib/aiApprovalTypes";

/** 自动刷新间隔（毫秒）：审批是短生命周期动作，5 秒足够及时且不会明显增加 I/O。 */
const POLL_INTERVAL_MS = 5_000;

/** 默认每页条数。 */
const DEFAULT_PAGE_SIZE = 50;

/** 状态筛选项：all 表示全部，其余值直接匹配审批库状态字符串。 */
const STATUS_TABS: { value: string; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "pending", label: "待批准" },
  { value: "approved", label: "已批准" },
  { value: "denied", label: "已拒绝" },
  { value: "expired", label: "已过期" },
  { value: "used", label: "已使用" },
  { value: "unknown", label: "结果未知" },
  { value: "executing", label: "执行中" },
];

/** Unix 秒 → 本机时间。 */
function formatUnix(unix: number): string {
  return new Date(unix * 1000).toLocaleString("zh-CN", { hour12: false });
}

/** AI 审批页。 */
export function Approvals() {
  // 审批记录与审批库路径
  const [items, setItems] = useState<ApiApproval[]>([]);
  const [storePath, setStorePath] = useState("");
  // 加载与刷新状态
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  // 错误文本；保留旧数据时在顶部提示
  const [error, setError] = useState<string | null>(null);
  // 最后同步时间（毫秒）
  const [lastUpdated, setLastUpdated] = useState<number | null>(null);
  // 状态筛选、关键词、分页
  const [filter, setFilter] = useState("all");
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(DEFAULT_PAGE_SIZE);
  const [offset, setOffset] = useState(0);
  // 当前打开的审批记录
  const [selected, setSelected] = useState<ApiApproval | null>(null);

  const toast = useToast();
  // 防重入：自动刷新与手动刷新不会并发读文件
  const busyRef = useRef(false);

  /** 读取审批库；silent=true 时不显示整页 loading。 */
  const load = useCallback(async (silent: boolean) => {
    if (busyRef.current) return;
    busyRef.current = true;
    if (silent) setRefreshing(true);
    else setLoading(true);
    try {
      const result = await listApprovals();
      setItems(result.items);
      setStorePath(result.store);
      setError(null);
      setLastUpdated(Date.now());
    } catch (caught) {
      setError(approvalErrorInfo(caught).message);
    } finally {
      busyRef.current = false;
      setLoading(false);
      setRefreshing(false);
    }
  }, []);

  // 首屏加载 + 定时静默刷新
  useEffect(() => {
    void load(false);
    const timer = window.setInterval(() => void load(true), POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  // 状态计数：筛选按钮上的数字来自当前已读取的最近 500 条
  const counts = useMemo(() => {
    const result: Record<string, number> = { all: items.length };
    for (const item of items) {
      result[item.status] = (result[item.status] ?? 0) + 1;
    }
    return result;
  }, [items]);

  // 状态 + 关键词筛选
  const filtered = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    return items.filter((item) => {
      if (filter !== "all" && item.status !== filter) return false;
      if (!keyword) return true;
      const haystack = [item.tool, item.operator, item.summary, item.target, item.agent_id]
        .filter((value): value is string => typeof value === "string")
        .join(" ")
        .toLowerCase();
      return haystack.includes(keyword);
    });
  }, [items, filter, query]);

  // 分页：审批库一次最多 500 条，本地分页不再发请求
  const pageCount = Math.max(1, Math.ceil(filtered.length / limit));
  const safeOffset = Math.min(offset, (pageCount - 1) * limit);
  const paged = filtered.slice(safeOffset, safeOffset + limit);

  // 数据变少时把 offset 收回最后一页，避免停在空白页
  useEffect(() => {
    if (offset !== safeOffset) setOffset(safeOffset);
  }, [offset, safeOffset]);

  const hasFilter = filter !== "all" || query.trim().length > 0;
  const errorOnly = error !== null && items.length === 0;
  const showAlert = error !== null && items.length > 0;

  /** 决策成功：就地替换记录，让表格状态立即更新。 */
  const handleDecided = (result: ApprovalDecisionResult) => {
    setItems((previous) =>
      previous.map((item) =>
        item.approval_id === result.approval.approval_id ? result.approval : item,
      ),
    );
    if (result.consent_token) {
      toast("已批准：consent_token 只显示一次", "success");
    } else {
      toast("审批已拒绝", "success");
    }
  };

  return (
    <section className="panel audit-panel" aria-label="AI 审批">
      {/* 面板头：标题 + 状态页签 + 关键词 + 刷新 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconShield className="i-14" /> AI 审批
          </span>
          <div className="segmented approval-segmented" role="tablist" aria-label="审批状态筛选">
            {STATUS_TABS.map((tab) => (
              <button
                key={tab.value}
                type="button"
                className={filter === tab.value ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={filter === tab.value}
                onClick={() => {
                  setFilter(tab.value);
                  setOffset(0);
                }}
              >
                {tab.label}
                <span className="seg-count">{counts[tab.value] ?? 0}</span>
              </button>
            ))}
          </div>
          <label className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              value={query}
              placeholder="工具 / 操作员 / 目标"
              aria-label="搜索审批记录"
              onChange={(event) => {
                setQuery(event.target.value);
                setOffset(0);
              }}
            />
          </label>
        </div>

        <div className="panel-actions">
          <span className="approval-pending-count">待批准 {counts.pending ?? 0}</span>
          <span className="listener-sync">
            最后同步 {lastUpdated === null ? "--:--:--" : new Date(lastUpdated).toLocaleTimeString("zh-CN", { hour12: false })}
          </span>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void load(true)}
            disabled={refreshing}
          >
            {refreshing ? "刷新中…" : "刷新"}
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据 */}
      {showAlert ? (
        <div className="audit-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
      ) : null}

      {/* 表格与空态 */}
      <div className={paged.length === 0 ? "table-wrap is-empty" : "table-wrap"}>
        <table className="session-table approval-table">
          <thead>
            <tr>
              <th className="col-status">状态</th>
              <th className="col-tool">工具</th>
              <th className="col-risk">风险</th>
              <th className="col-operator">操作员</th>
              <th className="col-target">目标</th>
              <th className="col-time">创建时间</th>
              <th className="col-actions">操作</th>
            </tr>
          </thead>
          <tbody>
            {paged.map((item) => (
              <tr key={item.approval_id} className="approval-row">
                <td>
                  <span className={`approval-status is-${item.status}`}>
                    {approvalStatusLabel(item.status)}
                  </span>
                </td>
                <td>
                  <div className="approval-tool-cell">
                    <strong className="mono">{item.tool}</strong>
                    <span>{item.summary || "无摘要"}</span>
                  </div>
                </td>
                <td>
                  <span className={item.risk === "danger" ? "approval-risk-danger" : ""}>
                    {approvalRiskLabel(item.risk)}
                  </span>
                </td>
                <td>{item.operator}</td>
                <td className="mono approval-target">{item.target ?? item.agent_id ?? "—"}</td>
                <td className="mono">{formatUnix(item.created_unix)}</td>
                <td>
                  <div className="row-actions">
                    <button
                      type="button"
                      className="row-action"
                      onClick={() => setSelected(item)}
                    >
                      {isDecidable(item.status) ? "审批" : "查看"}
                    </button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>

        <div className="empty">
          <div className="empty-icon">
            {errorOnly ? (
              <IconWarning className="i-20" />
            ) : loading ? (
              <IconRadar className="i-20" />
            ) : (
              <IconInbox className="i-20" />
            )}
          </div>
          <h3>
            {errorOnly
              ? "无法读取审批库"
              : loading
                ? "正在读取审批记录…"
                : hasFilter
                  ? "没有匹配的审批"
                  : "审批库为空"}
          </h3>
          <p>
            {errorOnly
              ? error
              : loading
                ? "正在读取本机 ai-core 审批记录。"
                : hasFilter
                  ? "调整状态筛选或搜索关键词后再试。"
                  : "MCP 写工具第一次调用时会在这里生成待批准记录。"}
          </p>
          <button type="button" className="btn btn-soft" onClick={() => void load(false)} disabled={loading}>
            {errorOnly ? "重试" : "刷新"}
          </button>
        </div>
      </div>

      {/* 面板脚：条数 + 审批库路径 + 本地分页 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取审批记录…"
            : `显示 ${paged.length} 条 · 筛选后 ${filtered.length} 条 · 共 ${items.length} 条`}
        </span>
        <span className="foot-meta">
          {storePath ? (
            <span className="approval-store" title={storePath}>
              审批库 {storePath}
            </span>
          ) : null}
          <Pager
            total={filtered.length}
            limit={limit}
            offset={safeOffset}
            disabled={refreshing}
            onOffsetChange={setOffset}
            onLimitChange={(next) => {
              setLimit(next);
              setOffset(0);
            }}
          />
        </span>
      </footer>

      {selected !== null ? (
        <ApprovalDialog
          approval={selected}
          onClose={() => setSelected(null)}
          onDecided={handleDecided}
        />
      ) : null}
    </section>
  );
}