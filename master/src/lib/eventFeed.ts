// 事件流数据层：把 `agent:event` 的原始载荷归一成可渲染的表格行。
//
// Rust 侧有两条导出形状（见 master/src-tauri/src/events.rs）：
// 1. `AgentResponse` 已拍平：`{ type:"AgentResponse", task_id, response_type, message, output, ... }`
// 2. 其余消息保留 Havoc 信封：`{ Head:{Event}, Body:{SubEvent, Info} }`
//
// 本模块只做形状识别、摘要拼装与级别归类；不订阅事件、不碰 React。
// 任何无法识别的形状统一返回 null，一条坏事件不能打断界面。

/** 事件族：与事件页页签一一对应。 */
export type EventFamily =
  /** 会话域：上线 / 下线 / 任务 / 回执 / 状态更新 / 重新注册 */ 
  | "session"
  /** 监听器域：新增 / 编辑 / 移除 / 标记 / 错误 */
  | "listener"
  /** 服务端域：运行日志 / profile / 数据库升降级 */
  | "teamserver"
  /** 其余家族：凭据、聊天、载荷构建、服务注册、操作员管理等 */
  | "other";

/** 事件级别：只影响行内着色与筛选，与 tracing 日志级别无关。 */
export type EventLevel =
  /** 正常进展 */
  | "info"
  /** 需要留意但不阻断 */
  | "warn"
  /** 失败或错误 */
  | "error";

/** 一行可渲染事件。 */
export interface EventRow {
  /** 行 id：时间戳 + 单调序号，用作 React key，不参与展示 */
  id: string;
  /** 收到事件的本地时间（毫秒时间戳） */
  at: number;
  /** 事件族，决定页签归属 */
  family: EventFamily;
  /** 子事件类型名，如 AgentNew / ListenerError */
  kind: string;
  /** 级别，决定行内颜色 */
  level: EventLevel;
  /** 一行中文摘要 */
  summary: string;
  /** 原始载荷 JSON（截断后），点击行时展开 */
  detail: string;
}

/** 内存缓冲上限与 detail 截断长度：前者丢头保尾，后者避免超长回执撑爆 DOM。 */
export const MAX_EVENT_ROWS = 5000;
export const MAX_DETAIL_CHARS = 4000;

/** 拍平回执的 type 标签，与 Rust 侧 AGENT_RESPONSE_TYPE 一致。 */
const AGENT_RESPONSE_TYPE = "AgentResponse";

/** 顶层事件码：Havoc 线格式 EventCode，数值与 common/src/operator/messages/codes.rs 一致。 */
const EVENT_INIT_CONNECTION = 0x1;
const EVENT_LISTENER = 0x2;
const EVENT_CREDENTIALS = 0x3;
const EVENT_CHAT = 0x4;
const EVENT_GATE = 0x5;
const EVENT_HOST_FILE = 0x6;
const EVENT_SESSION = 0x7;
const EVENT_SERVICE = 0x9;
const EVENT_TEAMSERVER = 0x10;
const EVENT_OPERATOR_MANAGEMENT = 0x11;

/** 会话子事件码（SessionCode）。 */
const SESSION_AGENT_NEW = 0x1;
const SESSION_AGENT_REMOVE = 0x2;
const SESSION_AGENT_TASK = 0x3;
const SESSION_AGENT_RESPONSE = 0x4;
const SESSION_AGENT_UPDATE = 0x5;
const SESSION_AGENT_REREGISTERED = 0x6;

/** 监听器子事件码（ListenerCode）。 */
const LISTENER_NEW = 0x1;
const LISTENER_EDIT = 0x2;
const LISTENER_REMOVE = 0x3;
const LISTENER_MARK = 0x4;
const LISTENER_ERROR = 0x5;

/** 服务端子事件码（TeamserverCode）。 */
const TEAMSERVER_LOG = 0x1;
const TEAMSERVER_PROFILE = 0x2;
const TEAMSERVER_DB_DEGRADED = 0x3;
const TEAMSERVER_DB_RECOVERED = 0x4;

/** 子事件码 → 类型名；未登记的子码在摘要里显示十六进制原值。 */
const SESSION_KIND: Record<number, string> = {
  [SESSION_AGENT_NEW]: "AgentNew",
  [SESSION_AGENT_REMOVE]: "AgentRemove",
  [SESSION_AGENT_TASK]: "AgentTask",
  [SESSION_AGENT_RESPONSE]: "AgentResponse",
  [SESSION_AGENT_UPDATE]: "AgentUpdate",
  [SESSION_AGENT_REREGISTERED]: "AgentReregistered",
};

/** 监听器子码 → 类型名。 */
const LISTENER_KIND: Record<number, string> = {
  [LISTENER_NEW]: "ListenerNew",
  [LISTENER_EDIT]: "ListenerEdit",
  [LISTENER_REMOVE]: "ListenerRemove",
  [LISTENER_MARK]: "ListenerMark",
  [LISTENER_ERROR]: "ListenerError",
};

/** 服务端子码 → 类型名。 */
const TEAMSERVER_KIND: Record<number, string> = {
  [TEAMSERVER_LOG]: "TeamserverLog",
  [TEAMSERVER_PROFILE]: "TeamserverProfile",
  [TEAMSERVER_DB_DEGRADED]: "DatabaseDegraded",
  [TEAMSERVER_DB_RECOVERED]: "DatabaseRecovered",
};

/** 顶层事件码 → 中文家族名，用于「其它」家族的摘要。 */
const EVENT_LABEL: Record<number, string> = {
  [EVENT_INIT_CONNECTION]: "连接初始化",
  [EVENT_CREDENTIALS]: "凭据",
  [EVENT_CHAT]: "聊天",
  [EVENT_GATE]: "载荷构建",
  [EVENT_HOST_FILE]: "主机文件",
  [EVENT_SERVICE]: "服务注册",
  [EVENT_OPERATOR_MANAGEMENT]: "操作员管理",
};

/** 行 id 的单调序号：同一毫秒内多条事件也能拿到唯一 key。 */
let rowSequence = 0;

/** 生成行 id；只在模块内使用，测试不依赖具体数值。 */
function nextRowId(at: number): string {
  rowSequence += 1;
  return `${at}-${rowSequence}`;
}

/** 取对象的可索引视图；非对象返回 null。 */
function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** 取字符串字段并去掉首尾空白；缺失或类型不符返回空串。 */
function str(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

/** 取数字字段；serde 可能把整数序列化成 number，这里只接受有限数字。 */
function num(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** 按「 · 」拼接非空片段，避免出现连续分隔符。 */
function joinParts(parts: string[]): string {
  return parts.filter((part) => part.length > 0).join(" · ");
}

/** 把协议载荷序列化成 detail 文本并截断；序列化失败时降级成占位文案。 */
function toDetail(value: unknown): string {
  let text: string;
  try {
    text = JSON.stringify(value) ?? "";
  } catch {
    text = "[无法序列化的载荷]";
  }
  return text.length > MAX_DETAIL_CHARS
    ? `${text.slice(0, MAX_DETAIL_CHARS)}…（已截断）`
    : text;
}

/** 会话域摘要：按子事件码挑选最有用的一两个字段。 */
function sessionSummary(subEvent: number, info: Record<string, unknown>): string {
  // 会话标识在三种消息里字段名不同，按优先级取第一个可用值。
  const agent = str(info.AgentID) || str(info.DemonID) || str(info.NameID);
  switch (subEvent) {
    case SESSION_AGENT_NEW:
    case SESSION_AGENT_REREGISTERED: {
      const host = str(info.Hostname) || str(info.NameID) || agent;
      const ip = str(info.InternalIP);
      const user = str(info.Username);
      const verb = subEvent === SESSION_AGENT_NEW ? "新会话上线" : "会话重新注册";
      return joinParts([`${verb} ${host || "未知主机"}`, ip ? `(${ip})` : "", user]);
    }
    case SESSION_AGENT_REMOVE:
      return `会话下线 ${agent || "未知会话"}`;
    case SESSION_AGENT_TASK: {
      const command = joinParts([str(info.Command), str(info.SubCommand)]);
      const task = str(info.TaskMessage) || command;
      return joinParts([`任务下发 ${agent || "未知会话"}`, task]);
    }
    case SESSION_AGENT_UPDATE:
      return joinParts([`会话状态更新 ${agent || "未知会话"}`, str(info.Marked)]);
    case SESSION_AGENT_RESPONSE: {
      const message = str(info.Message);
      return joinParts([`任务回执 ${agent || "未知会话"}`, message]);
    }
    default:
      return `会话事件 0x${subEvent.toString(16)}`;
  }
}

/** 监听器域摘要。 */
function listenerSummary(subEvent: number, info: Record<string, unknown>): string {
  const name = str(info.Name) || "未命名监听器";
  switch (subEvent) {
    case LISTENER_NEW:
    case LISTENER_EDIT: {
      const verb = subEvent === LISTENER_NEW ? "监听器新增" : "监听器编辑";
      return joinParts([`${verb} ${name}`, str(info.Protocol), str(info.HostBind) || str(info.PortBind)]);
    }
    case LISTENER_REMOVE:
      return `监听器移除 ${name}`;
    case LISTENER_MARK:
      return joinParts([`监听器标记 ${name}`, str(info.Mark)]);
    case LISTENER_ERROR:
      return `监听器错误 ${name}：${str(info.Error) || "未提供原因"}`;
    default:
      return `监听器事件 0x${subEvent.toString(16)}`;
  }
}

/** 服务端域摘要。 */
function teamserverSummary(subEvent: number, info: Record<string, unknown>): string {
  switch (subEvent) {
    case TEAMSERVER_LOG:
      return str(info.Text) || "服务端日志";
    case TEAMSERVER_PROFILE:
      return "服务端 profile 已更新";
    case TEAMSERVER_DB_DEGRADED:
      return `数据库降级：${str(info.Message) || "连续健康检查失败"}`;
    case TEAMSERVER_DB_RECOVERED:
      return `数据库已恢复${str(info.Message) ? `：${str(info.Message)}` : ""}`;
    default:
      return `服务端事件 0x${subEvent.toString(16)}`;
  }
}

/** 其它家族摘要：尽量取载荷里最像「一句话」的字段。 */
function otherSummary(event: number, subEvent: number, info: Record<string, unknown>): string {
  const family = EVENT_LABEL[event] ?? `Event 0x${event.toString(16)}`;
  const text = str(info.Message) || str(info.Text) || str(info.Name) || str(info.path) || "";
  return joinParts([`${family}事件 0x${subEvent.toString(16)}`, text]);
}

/** 拍平回执的级别：Demon 只用 INFO / GOOD / ERROR / EXIT，ERROR 归红，其余归绿。 */
function agentResponseLevel(responseType: string): EventLevel {
  const upper = responseType.toUpperCase();
  if (upper === "ERROR") return "error";
  if (upper === "WARN" || upper === "WARNING") return "warn";
  return "info";
}

/**
 * 把一条 `agent:event` 载荷归一成事件行。
 *
 * @param payload Rust 侧 `app.emit` 的任意 JSON 载荷
 * @param at 收到事件的本地时间；测试可传入固定值
 * @returns 可渲染的行；无法识别的形状返回 null
 */
export function describeEvent(payload: unknown, at: number = Date.now()): EventRow | null {
  const root = asRecord(payload);
  if (root === null) return null;

  // 形状一：已拍平的 agent 任务回执。
  if (root.type === AGENT_RESPONSE_TYPE) {
    const responseType = str(root.response_type);
    const responseMessage = str(root.message);
    const taskId = str(root.task_id);
    const demonId = str(root.demon_id);
    const commandId = str(root.command_id);
    const summary = joinParts([
      `任务回执 ${demonId || "未知会话"}${commandId ? ` #${commandId}` : ""}`,
      responseType,
      taskId ? `任务 ${taskId}` : "",
      responseMessage,
    ]);
    return {
      id: nextRowId(at),
      at,
      family: "session",
      kind: AGENT_RESPONSE_TYPE,
      level: agentResponseLevel(responseType),
      summary,
      detail: toDetail(root),
    };
  }

  // 形状二：Havoc 信封。
  const head = asRecord(root.Head);
  const body = asRecord(root.Body);
  const event = num(head?.Event);
  const subEvent = num(body?.SubEvent);
  if (event === undefined || subEvent === undefined) return null;

  const info = asRecord(body?.Info) ?? {};
  let family: EventFamily = "other";
  let kind = `Event0x${event.toString(16)}`;
  let level: EventLevel = "info";
  let summary: string;

  if (event === EVENT_SESSION) {
    family = "session";
    kind = SESSION_KIND[subEvent] ?? kind;
    summary = sessionSummary(subEvent, info);
  } else if (event === EVENT_LISTENER) {
    family = "listener";
    kind = LISTENER_KIND[subEvent] ?? kind;
    level = subEvent === LISTENER_ERROR ? "error" : "info";
    summary = listenerSummary(subEvent, info);
  } else if (event === EVENT_TEAMSERVER) {
    family = "teamserver";
    kind = TEAMSERVER_KIND[subEvent] ?? kind;
    level = subEvent === TEAMSERVER_DB_DEGRADED ? "warn" : "info";
    summary = teamserverSummary(subEvent, info);
  } else {
    summary = otherSummary(event, subEvent, info);
  }

  return {
    id: nextRowId(at),
    at,
    family,
    kind,
    level,
    summary,
    detail: toDetail(info),
  };
}

/** 裁剪事件缓冲：只保留最近 limit 条，丢头保尾。 */
export function trimEvents(rows: EventRow[], limit: number = MAX_EVENT_ROWS): EventRow[] {
  return rows.length <= limit ? rows : rows.slice(rows.length - limit);
}