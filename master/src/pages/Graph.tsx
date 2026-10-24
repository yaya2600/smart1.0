// 会话图谱页：用 SVG 画出「监听器 → Teamserver → Agent」三列拓扑。
//
// 数据全部来自真实接口：
// - 监听器：useListeners() → GET /api/v1/listeners
// - Agent：useSessions() → GET /api/v1/agents
// 布局计算在 lib/graphLayout.ts 中完成并有单元测试，页面只负责渲染。
import { useMemo } from "react";
import { IconGraph, IconWarning } from "../components/icons";
import { formatClock, isListenerRunning } from "../lib/listenerFormat";
import { GRAPH_COLUMN_X, layoutGraph } from "../lib/graphLayout";
import type { GraphNodeKind } from "../lib/graphLayout";
import { useListeners } from "../lib/useListeners";
import { useSessions } from "../lib/useSessions";

/** 节点矩形的半宽：按类型给不同宽度，agent 需要放下主机名与 id。 */
const NODE_HALF_WIDTH: Record<GraphNodeKind, number> = {
  listener: 84,
  server: 84,
  agent: 88,
};

/** 节点矩形高度，单位：SVG 用户坐标。 */
const NODE_HEIGHT = 58;

/** 节点圆角半径，单位：SVG 用户坐标。 */
const NODE_RADIUS = 10;

/** 主标题最大字符数：超出截断，避免长主机名压出节点。 */
const LABEL_MAX_CHARS = 20;

/** 副标题最大字符数。 */
const SUBLABEL_MAX_CHARS = 26;

/** 三列标题的纵坐标，放在画布顶部留白内。 */
const COLUMN_LABEL_Y = 22;

/**
 * 截断过长文本。
 *
 * SVG 的 text 不会自动省略，必须在进入渲染前按字符数裁剪。
 *
 * @param text 原始文本
 * @param max 最大字符数（含省略号）
 * @returns 原文本或截断后的文本
 */
function truncate(text: string, max: number): string {
  if (text.length <= max) return text;
  return text.slice(0, Math.max(0, max - 1)) + "…";
}

/** 会话图谱页。 */
export function Graph() {
  // 两路真实数据各自维护轮询与错误，互不阻塞
  const {
    sessions,
    error: sessionsError,
    loading: sessionsLoading,
    refresh: refreshSessions,
  } = useSessions();
  const {
    listeners,
    error: listenersError,
    refreshing: listenersRefreshing,
    lastUpdated: listenersUpdatedAt,
    refresh: refreshListeners,
  } = useListeners();

  // 布局只依赖列表内容，列表未变时不重复计算
  const layout = useMemo(
    () =>
      layoutGraph({
        listeners: listeners.map((item) => ({
          name: item.name,
          running: isListenerRunning(item),
        })),
        agents: sessions.map((item) => ({
          id: item.id,
          host: item.host,
          listener: item.listener,
          online: item.status === "active",
        })),
      }),
    [listeners, sessions],
  );

  // id → 节点 的索引：连线需要两端的坐标
  const nodeById = useMemo(
    () => new Map(layout.nodes.map((node) => [node.id, node] as const)),
    [layout.nodes],
  );

  const noListeners = listeners.length === 0;
  const noAgents = sessions.length === 0;
  const bothEmpty = noListeners && noAgents;
  // 任一接口失败都提示，但另一方仍照常绘制
  const errorText = sessionsError ?? listenersError;

  /** 同时刷新两路数据。 */
  const refreshAll = () => {
    void refreshSessions();
    void refreshListeners();
  };

  return (
    <section className="panel graph-panel" aria-label="会话图谱">
      <div className="panel-head">
        <span className="panel-title">
          <IconGraph className="i-16" />
          会话图谱
        </span>
        <div className="panel-actions">
          <span className="listener-sync">
            监听器 {listeners.length} · Agent {sessions.length}
          </span>
          <button
            type="button"
            className="btn btn-soft"
            onClick={refreshAll}
            disabled={listenersRefreshing || sessionsLoading}
          >
            {listenersRefreshing || sessionsLoading ? "刷新中…" : "刷新"}
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据时只提示，不清空已画出的拓扑 */}
      {errorText ? (
        <div className="listener-alert" role="status" title={errorText}>
          <IconWarning className="i-14" />
          <span>最近一次同步失败，当前展示的是上一次成功的数据。</span>
        </div>
      ) : null}

      <div className="graph-body">
        {bothEmpty ? (
          <div className="graph-empty" role="status">
            <div className="empty-icon">
              <IconGraph className="i-16" />
            </div>
            <h3>还没有可绘制的节点</h3>
            <p>先在「监听管理」创建并启动监听器，再等待 agent 回连。</p>
          </div>
        ) : (
          <>
            {/* 单侧为空时给出明确原因，而不是画一张看不懂的半张图 */}
            {noListeners ? (
              <div className="graph-note">当前没有监听器：Agent 连线仍按真实会话数据绘制。</div>
            ) : null}
            {noAgents ? (
              <div className="graph-note">当前没有 Agent 会话：等待 agent 回连后会出现在右列。</div>
            ) : null}

            <svg
              className="graph-canvas"
              viewBox={`0 0 ${layout.width} ${layout.height}`}
              width={layout.width}
              height={layout.height}
              role="img"
              aria-label="监听器、Teamserver 与 Agent 的拓扑图"
            >
              {/* 列标题：与节点列横坐标对齐，说明三列含义 */}
              <text className="graph-column-label" x={GRAPH_COLUMN_X.listener} y={COLUMN_LABEL_Y} textAnchor="middle">
                监听器
              </text>
              <text className="graph-column-label" x={GRAPH_COLUMN_X.server} y={COLUMN_LABEL_Y} textAnchor="middle">
                Teamserver
              </text>
              <text className="graph-column-label" x={GRAPH_COLUMN_X.agent} y={COLUMN_LABEL_Y} textAnchor="middle">
                Agent
              </text>

              {/* 连线先画，节点覆盖在上层，避免线头穿进节点内部 */}
              {layout.edges.map((edge) => {
                const from = nodeById.get(edge.from);
                const to = nodeById.get(edge.to);
                if (!from || !to) return null;
                return (
                  <line
                    key={edge.id}
                    className={edge.online ? "graph-edge" : "graph-edge is-offline"}
                    x1={from.x}
                    y1={from.y}
                    x2={to.x}
                    y2={to.y}
                  />
                );
              })}

              {layout.nodes.map((node) => {
                const halfWidth = NODE_HALF_WIDTH[node.kind];
                const className = [
                  "graph-node",
                  `is-${node.kind}`,
                  node.online ? "is-online" : "is-offline",
                ].join(" ");
                return (
                  <g key={node.id} className={className} transform={`translate(${node.x} ${node.y})`}>
                    {/* 完整文本放在 title 里，截断后仍可悬停查看 */}
                    <title>{`${node.label} · ${node.sublabel}`}</title>
                    <rect
                      x={-halfWidth}
                      y={-NODE_HEIGHT / 2}
                      width={halfWidth * 2}
                      height={NODE_HEIGHT}
                      rx={NODE_RADIUS}
                      ry={NODE_RADIUS}
                    />
                    <text className="graph-node-label" x={0} y={-4} textAnchor="middle">
                      {truncate(node.label, LABEL_MAX_CHARS)}
                    </text>
                    <text className="graph-node-sub" x={0} y={13} textAnchor="middle">
                      {truncate(node.sublabel, SUBLABEL_MAX_CHARS)}
                    </text>
                  </g>
                );
              })}
            </svg>
          </>
        )}
      </div>

      <footer className="panel-foot">
        <span>
          在线 {sessions.filter((item) => item.status === "active").length} · 离线{" "}
          {sessions.filter((item) => item.status !== "active").length}
        </span>
        <span className="foot-meta">
          <span className="legend-item is-active">
            <i className="legend-dot" aria-hidden="true" />
            在线
          </span>
          <span className="legend-item is-sleep">
            <i className="legend-dot is-sleep" aria-hidden="true" />
            离线
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>监听器同步 {formatClock(listenersUpdatedAt)}</span>
        </span>
      </footer>
    </section>
  );
}