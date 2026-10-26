// AI 运行面板（最小版）：当前待审批 + 最近 20 条工具调用。
//
// 只读展示：调用记录来自本机 `ai-core` 的 calls.jsonl，审批来自同一套审批库。
// 页面每 5 秒静默刷新；结果句柄可点开分页查看，不做流式对话（留给 M3）。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AiResultDialog } from "../components/AiResultDialog";
import { IconInbox, IconList, IconRadar, IconShield, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  approvalErrorInfo,
  approvalRiskLabel,
  approvalStatusLabel,
  listApprovals,
} from "../lib/aiApprovals";
import type { ApiApproval } from "../lib/aiApprovalTypes";
import {
  CALL_FETCH_LIMIT,
  CALL_SCAN_LIMIT,
  callStatusLabel,
  filterCallsByWriteTools,
  formatDuration,
  listCalls,
  loadAiConfig,
} from "../lib/aiCalls";
import type { AiConfig, ApiCallRecord } from "../lib/aiCallTypes";

/** 自动刷新间隔（毫秒）：与审批页保持一致。 */
const POLL_INTERVAL_MS = 5_000;

/** 调用时间显示：只到秒，表格里不占宽度。 */
function formatCallTime(record: ApiCallRecord): string {
  const date = new Date(record.created_unix * 1000);
  return Number.isNaN(date.getTime())
    ? record.created_at
    : date.toLocaleTimeString("zh-CN", { hour12: false });
}

/** AI 运行面板。 */
export function AiOperator() {
  // 审批、调用与配置
  const [approvals, setApprovals] = useState<ApiApproval[]>([]);
  const [calls, setCalls] = useState<ApiCallRecord[]>([]);
  const [config, setConfig] = useState<AiConfig>({ write_tools: true });
  // 加载状态与错误
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastUpdated, setLastUpdated] = useState<number | null>(null);
  // 当前查看的结果句柄
  const [selectedHandle, setSelectedHandle] = useState<string | null>(null);

  const toast = useToast();
  // 防重入：定时刷新与手动刷新不会并发读文件
  const busyRef = useRef(false);
  // 上一次写工具开关，用于只在状态变化时提示一次
  const lastWriteToolsRef = useRef<boolean | null>(null);

  /** 读取审批、调用与配置；silent=true 时不显示整页 loading。 */
  const load = useCallback(async (silent: boolean) => {
    if (busyRef.current) return;
    busyRef.current = true;
    if (silent) setRefreshing(true);
    else setLoading(true);
    try {
      const [approvalResult, callResult, configResult] = await Promise.all([
        listApprovals(),
        listCalls(CALL_SCAN_LIMIT),
        loadAiConfig(),
      ]);
      setApprovals(approvalResult.items);
      setCalls(callResult.items);
      setConfig(configResult);
      setError(null);
      setLastUpdated(Date.now());
      if (lastWriteToolsRef.current !== null && lastWriteToolsRef.current !== configResult.write_tools) {
        toast(
          configResult.write_tools ? "写工具已开启" : "写工具已关闭：写操作记录已隐藏",
          configResult.write_tools ? "success" : "warn",
        );
      }
      lastWriteToolsRef.current = configResult.write_tools;
    } catch (caught) {
      setError(approvalErrorInfo(caught).message);
    } finally {
      busyRef.current = false;
      setLoading(false);
      setRefreshing(false);
    }
  }, [toast]);

  // 首屏加载 + 定时静默刷新
  useEffect(() => {
    void load(false);
    const timer = window.setInterval(() => void load(true), POLL_INTERVAL_MS);
    // 窗口重新可见时立刻补一次，避免长时间后台后的旧数据
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") void load(true);
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [load]);

  // 待审批始终按全量审批库过滤；写工具关闭时隐藏写调用，再取最近 20 条
  const pending = useMemo(
    () => approvals.filter((item) => item.status === "pending"),
    [approvals],
  );
  const visibleCalls = useMemo(
    () => filterCallsByWriteTools(calls, config.write_tools).slice(0, CALL_FETCH_LIMIT),
    [calls, config.write_tools],
  );

  const errorOnly = error !== null && approvals.length === 0 && calls.length === 0;
  const showAlert = error !== null && !errorOnly;

  return (
    <div className="ai-operator-page" aria-label="AI 运行面板">
      {/* 左：当前待审批 */}
      <section className="panel ai-pending-panel" aria-label="当前待审批">
        <div className="panel-head">
          <span className="panel-title">
            <IconShield className="i-14" /> 当前待审批
          </span>
          <div className="panel-actions">
            <span className="approval-pending-count">待批准 {pending.length}</span>
            <button
              type="button"
              className="row-action"
              onClick={() => {
                window.location.hash = "#/approvals";
              }}
            >
              去审批
            </button>
          </div>
        </div>

        <div className="ai-pending-body">
          {pending.length === 0 ? (
            <div className="ai-pending-empty">
              <IconInbox className="i-20" />
              <span>{loading ? "正在读取审批库…" : "当前没有待审批记录"}</span>
            </div>
          ) : (
            <ul className="ai-pending-list">
              {pending.map((item) => (
                <li key={item.approval_id} className="ai-pending-item">
                  <div className="ai-pending-title">
                    <strong className="mono">{item.tool}</strong>
                    <span className={item.risk === "danger" ? "approval-risk-danger" : ""}>
                      {approvalRiskLabel(item.risk)}
                    </span>
                  </div>
                  <p>{item.summary || "无摘要"}</p>
                  <div className="ai-pending-meta mono">
                    <span title={item.target ?? item.agent_id ?? ""}>
                      {item.target ?? item.agent_id ?? "无目标"}
                    </span>
                    <span>{item.operator}</span>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </div>

        <footer className="panel-foot">
          <span>{loading ? "正在读取审批记录…" : `共 ${pending.length} 条待批准`}</span>
          <span className="foot-meta">{approvalStatusLabel("pending")}</span>
        </footer>
      </section>

      {/* 右：最近调用 */}
      <section className="panel ai-calls-panel" aria-label="最近工具调用">
        <div className="panel-head">
          <span className="panel-title">
            <IconList className="i-14" /> 最近工具调用
          </span>
          <div className="panel-actions">
            {!config.write_tools ? <span className="ai-write-off">写工具已关闭</span> : null}
            <span className="listener-sync">
              最后同步{" "}
              {lastUpdated === null
                ? "--:--:--"
                : new Date(lastUpdated).toLocaleTimeString("zh-CN", { hour12: false })}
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

        {showAlert ? (
          <div className="audit-alert" role="alert">
            <IconWarning className="i-14" />
            <span>刷新失败，显示上次成功数据：{error}</span>
          </div>
        ) : null}

        <div className={visibleCalls.length === 0 ? "table-wrap is-empty" : "table-wrap"}>
          <table className="session-table ai-calls-table">
            <thead>
              <tr>
                <th className="col-time">时间</th>
                <th className="col-tool">工具</th>
                <th className="col-target">目标</th>
                <th className="col-status">状态</th>
                <th className="col-duration">耗时</th>
                <th className="col-result">结果</th>
              </tr>
            </thead>
            <tbody>
              {visibleCalls.map((record) => (
                <tr key={record.call_id}>
                  <td className="mono">{formatCallTime(record)}</td>
                  <td>
                    <span className="ai-call-tool mono">{record.tool}</span>
                    {record.write ? <span className="ai-write-tag">写</span> : null}
                  </td>
                  <td className="mono ai-call-target" title={record.target}>
                    {record.target || "—"}
                  </td>
                  <td>
                    <span className={`call-status is-${record.status}`}>
                      {callStatusLabel(record.status)}
                    </span>
                    {record.error_code ? (
                      <span className="ai-call-code mono">{record.error_code}</span>
                    ) : null}
                  </td>
                  <td className="mono">{formatDuration(record.duration_ms)}</td>
                  <td>
                    {record.result_handle ? (
                      <button
                        type="button"
                        className="row-action"
                        onClick={() => setSelectedHandle(record.result_handle ?? null)}
                      >
                        查看结果
                      </button>
                    ) : (
                      <span className="ai-call-none">—</span>
                    )}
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
                ? "无法读取调用记录"
                : loading
                  ? "正在读取调用记录…"
                  : "最近没有工具调用"}
            </h3>
            <p>
              {errorOnly
                ? error
                : loading
                  ? "正在读取本机 ai-core 调用记录。"
                  : config.write_tools
                    ? "MCP 工具每次调用都会在这里留下一条元数据记录。"
                    : "写工具已关闭，只显示只读调用记录。"}
            </p>
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => void load(false)}
              disabled={loading}
            >
              {errorOnly ? "重试" : "刷新"}
            </button>
          </div>
        </div>

        <footer className="panel-foot">
          <span>
            {loading
              ? "正在读取调用记录…"
              : `显示 ${visibleCalls.length} 条 · 最近 ${CALL_FETCH_LIMIT} 条为上限`}
          </span>
          <span className="foot-meta">
            {!config.write_tools ? <span className="ai-write-off">写操作记录已隐藏</span> : null}
          </span>
        </footer>
      </section>

      {selectedHandle !== null ? (
        <AiResultDialog handle={selectedHandle} onClose={() => setSelectedHandle(null)} />
      ) : null}
    </div>
  );
}
