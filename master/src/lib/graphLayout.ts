// 会话图谱的纯布局计算：把监听器、teamserver、agent 排成三列并算出连线。
//
// 单独抽成纯函数的原因：
// - 布局是确定性的几何计算，与 React 渲染无关，可以在 node 里直接单测；
// - 页面只负责把节点画成 SVG，不再关心坐标与宽高。
//
// 数据来源均为真实接口：
// - 监听器：GET /api/v1/listeners
// - agent：GET /api/v1/agents（经 useSessions 映射后的 SessionRecord）

/** 画布逻辑宽度，单位：SVG 用户坐标。 */
export const GRAPH_WIDTH = 980;

/** 上下留白，单位：SVG 用户坐标。 */
const GRAPH_PADDING_Y = 44;

/** 单列内相邻节点的最小垂直间距，单位：SVG 用户坐标。 */
const ROW_GAP = 78;

/** 画布最小高度，单位：SVG 用户坐标。 */
const MIN_GRAPH_HEIGHT = 360;

/** 三列的横坐标：监听器 / teamserver / agent。 */
export const GRAPH_COLUMN_X = {
  listener: 148,
  server: 490,
  agent: 832,
} as const;

/** 节点类型：决定图标与配色。 */
export type GraphNodeKind = "listener" | "server" | "agent";

/** 布局输入：监听器只关心名称与运行态，agent 只关心展示字段。 */
export interface GraphListenerInput {
  /** 监听器名称 */
  name: string;
  /** 是否运行中；false 时连线画虚线 */
  running: boolean;
}

/** 布局输入的 agent 条目。 */
export interface GraphAgentInput {
  /** 会话短 id（8 位十六进制） */
  id: string;
  /** 主机名 */
  host: string;
  /** 该 agent 使用的监听器名；可能与任何现存监听器都不匹配 */
  listener: string;
  /** 是否在线（心跳未超时）；false 时连线画虚线 */
  online: boolean;
}

/** 布局输入。 */
export interface GraphInput {
  /** 监听器列表 */
  listeners: GraphListenerInput[];
  /** agent 列表 */
  agents: GraphAgentInput[];
}

/** 布局后的节点。 */
export interface GraphNode {
  /** 稳定 id：listener:<name> / server / agent:<id> */
  id: string;
  /** 节点类型 */
  kind: GraphNodeKind;
  /** 主标题（监听器名 / Teamserver / 主机名） */
  label: string;
  /** 副标题（协议状态 / 角色 / agent id） */
  sublabel: string;
  /** 中心横坐标 */
  x: number;
  /** 中心纵坐标 */
  y: number;
  /** 是否处于活动状态；离线节点用灰色描边 */
  online: boolean;
}

/** 布局后的连线。 */
export interface GraphEdge {
  /** 稳定 id，由两端节点 id 拼成 */
  id: string;
  /** 起点节点 id */
  from: string;
  /** 终点节点 id */
  to: string;
  /** 连线语义：监听器接入 teamserver / teamserver 下发到 agent */
  kind: "listener-server" | "server-agent";
  /** 端点是否在线；false 时画虚线 */
  online: boolean;
}

/** 布局结果。 */
export interface GraphLayout {
  /** 画布宽 */
  width: number;
  /** 画布高 */
  height: number;
  /** 全部节点：监听器列 + server + agent 列 */
  nodes: GraphNode[];
  /** 全部连线 */
  edges: GraphEdge[];
}

/**
 * 计算一列的纵坐标：整列在画布内垂直居中。
 *
 * @param count 该列节点数
 * @param height 画布高度
 * @returns 按顺序排列的纵坐标数组
 */
function columnYs(count: number, height: number): number[] {
  if (count === 0) return [];
  const span = (count - 1) * ROW_GAP;
  const start = Math.max(GRAPH_PADDING_Y, (height - span) / 2);
  return Array.from({ length: count }, (_unused, index) => start + index * ROW_GAP);
}

/**
 * 排版三列节点并生成连线。
 *
 * 连线规则：每个监听器连到 teamserver；teamserver 连到每个 agent。
 * agent 与监听器的归属关系通过 agent 节点的副标题展示，不再画跨列斜线，
 * 避免大量会话时连线互相压盖。
 *
 * @param input 监听器与 agent 列表
 * @returns 画布尺寸、节点与连线
 */
export function layoutGraph(input: GraphInput): GraphLayout {
  const listenerCount = input.listeners.length;
  const agentCount = input.agents.length;
  const rows = Math.max(1, listenerCount, agentCount);
  const height = Math.max(
    MIN_GRAPH_HEIGHT,
    GRAPH_PADDING_Y * 2 + (rows - 1) * ROW_GAP,
  );

  const listenerYs = columnYs(listenerCount, height);
  const agentYs = columnYs(agentCount, height);
  // server 只有一个，永远放在画布正中
  const serverY = height / 2;

  const nodes: GraphNode[] = [];
  const edges: GraphEdge[] = [];

  input.listeners.forEach((listener, index) => {
    const id = `listener:${listener.name}`;
    nodes.push({
      id,
      kind: "listener",
      label: listener.name,
      sublabel: listener.running ? "运行中" : "未运行",
      x: GRAPH_COLUMN_X.listener,
      y: listenerYs[index],
      online: listener.running,
    });
    edges.push({
      id: `${id}->server`,
      from: id,
      to: "server",
      kind: "listener-server",
      online: listener.running,
    });
  });

  nodes.push({
    id: "server",
    kind: "server",
    label: "Teamserver",
    sublabel: "调度核心",
    x: GRAPH_COLUMN_X.server,
    y: serverY,
    online: true,
  });

  input.agents.forEach((agent, index) => {
    const id = `agent:${agent.id}`;
    nodes.push({
      id,
      kind: "agent",
      label: agent.host || agent.id,
      sublabel: `${agent.id} · ${agent.listener || "未知监听器"}`,
      x: GRAPH_COLUMN_X.agent,
      y: agentYs[index],
      online: agent.online,
    });
    edges.push({
      id: `server->${id}`,
      from: "server",
      to: id,
      kind: "server-agent",
      online: agent.online,
    });
  });

  return { width: GRAPH_WIDTH, height, nodes, edges };
}