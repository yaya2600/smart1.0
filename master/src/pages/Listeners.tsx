// 监听管理页：真实监听器列表，数据来自 teamserver `GET /api/v1/listeners`。
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useMemo, useState } from "react";
import { IconInbox, IconRadar, IconWarning } from "../components/icons";
import { ListenerRow } from "../components/ListenerRow";
import { formatClock, isListenerRunning } from "../lib/listenerFormat";
import { useListeners } from "../lib/useListeners";

/** 状态筛选：all=全部、running=运行中、inactive=未运行（含 Created/Stopped/Error）。 */
type StatusFilter = "all" | "running" | "inactive";

/** 页签定义：顺序即界面按钮顺序。 */
const STATUS_TABS: { key: StatusFilter; label: string }[] = [
  { key: "all", label: "全部监听器" },
  { key: "running", label: "运行中" },
  { key: "inactive", label: "未运行" },
];

/** 表头列定义：顺序必须与 ListenerRow 的 <td> 顺序严格一致。 */
const HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-name", label: "监听器" },
  { className: "col-proto", label: "协议" },
  { className: "col-bind", label: "绑定地址" },
  { className: "col-target", label: "回连目标" },
  { className: "col-status", label: "状态" },
  { className: "col-params", label: "运行参数" },
];

export function Listeners() {
  const { listeners, loading, refreshing, error, lastUpdated, refresh } = useListeners();
  // 当前状态筛选
  const [filter, setFilter] = useState<StatusFilter>("all");

  // 页签计数：运行中与未运行互斥，全部为两者之和
  const counts = useMemo(() => {
    const running = listeners.filter(isListenerRunning).length;
    return { all: listeners.length, running, inactive: listeners.length - running };
  }, [listeners]);

  // 可见监听器：按状态筛选后的结果
  const visible = useMemo(() => {
    if (filter === "running") {
      return listeners.filter(isListenerRunning);
    }
    if (filter === "inactive") {
      return listeners.filter((listener) => !isListenerRunning(listener));
    }
    return listeners;
  }, [filter, listeners]);

  // 空态判定：筛选后没有数据，或首屏仍在加载
  const isEmpty = visible.length === 0;
  // 只有「已有成功数据、本次刷新失败」时才显示顶部告警条
  const showAlert = error !== null && listeners.length > 0;
  // 从未成功过且当前失败：空态直接展示错误原因
  const errorOnly = error !== null && listeners.length === 0;

  return (
    <section className="panel listener-panel" aria-label="监听管理">
      {/* 面板头：标题 + 状态页签 + 同步信息与刷新按钮 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconRadar className="i-14" /> 监听管理
          </span>
          <div className="segmented" role="tablist" aria-label="按运行状态筛选">
            {STATUS_TABS.map((tab) => (
              <button
                key={tab.key}
                className={filter === tab.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={filter === tab.key}
                onClick={() => setFilter(tab.key)}
              >
                {tab.label} <span className="seg-count">{counts[tab.key]}</span>
              </button>
            ))}
          </div>
        </div>
        <div className="panel-actions">
          <span className="listener-sync">最后同步 {formatClock(lastUpdated)}</span>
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
        <div className="listener-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <table className="session-table listener-table">
          <thead>
            <tr>
              {HEADER_COLUMNS.map((column) => (
                <th key={column.className} className={column.className}>
                  {column.label}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {visible.map((listener) => (
              <ListenerRow key={listener.name} listener={listener} />
            ))}
          </tbody>
        </table>

        {/* 空态：加载中 / 加载失败 / 无监听器 / 筛选无结果 */}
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
            {errorOnly ? "无法加载监听器" : loading ? "正在加载监听器…" : "没有匹配的监听器"}
          </h3>
          <p>
            {errorOnly
              ? error
              : loading
                ? "正在从 teamserver 读取真实配置。"
                : filter === "all"
                  ? "teamserver 当前没有已配置的监听器。"
                  : "切换筛选条件查看其他监听器。"}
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

      {/* 面板脚：汇总数 + 状态图例 + 最后同步 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取监听器…"
            : `显示 ${visible.length} 个监听器 · 共 ${listeners.length} 个`}
        </span>
        <span className="foot-meta">
          <span className="legend-item is-active">
            <i className="legend-dot" aria-hidden="true" />
            运行中 {counts.running}
          </span>
          <span className="legend-item is-sleep">
            <i className="legend-dot is-sleep" aria-hidden="true" />
            未运行 {counts.inactive}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>最后同步 {formatClock(lastUpdated)}</span>
        </span>
      </footer>
    </section>
  );
}