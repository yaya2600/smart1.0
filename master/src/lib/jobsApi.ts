// 作业中心（待执行队列）页的纯函数与类型层。
//
// 数据来自 Tauri 命令 `job_list`，服务端回执是 snake_case 的 JSON
// （`agent_id`、`command_id`、`request_id` 等），页面内部统一转成 camelCase，
// 渲染代码不再关心传输形状。
//
// 本模块不碰 DOM、不碰 Tauri：查询归一、回执容错与分页夹取全是可单测的
// 纯函数，用 `node --experimental-strip-types --test` 直接跑。

import { tauriInvoke } from "./apiClient.ts";

/** 分页默认条数：与 core 的 `DEFAULT_PAGE_LIMIT`（50）保持一致。 */
export const DEFAULT_JOB_PAGE_SIZE = 50;

/** 分页最小条数：core 会把 0 夹到下限，前端提前对齐。 */
export const MIN_JOB_PAGE_SIZE = 1;

/** 分页最大条数：与 core 的 `MAX_PAGE_LIMIT`（200）保持一致，超出会被截断。 */
export const MAX_JOB_PAGE_SIZE = 200;

/** 命令号的下界：`u32` 从 0 开始，负数在传输层就不该出现。 */
const MIN_COMMAND_ID = 0;

/** 单条排队任务：字段逐条对应 `job.list` 返回的 `JobSummary`。 */
export interface JobSummary {
  /** agent 编号，八位大写十六进制（例如 `0000002A`） */
  agentId: string;
  /** Demon 命令号（`CommandID`），例如 15 = shell、1024 = ls */
  commandId: number;
  /** 请求编号，大写十六进制且不带前导零 */
  requestId: string;
  /** 任务号，通常是发起时生成的唯一串，用于和会话记录对齐 */
  taskId: string;
  /** 命令行文本，agent 侧执行前会原样写进日志 */
  commandLine: string;
  /** 入队时间，UTC RFC 3339 字符串 */
  createdAt: string;
  /** 发起操作者；单机部署恒为 `local`，缺失时为 null */
  operator: string | null;
  /** 载荷字节数（加密前明文长度） */
  payloadSize: number;
}

/** 一页排队任务：`total` 是过滤后的全量条数，`items` 是当前页。 */
export interface JobPage {
  /** 满足过滤条件的总条数 */
  total: number;
  /** 服务端实际采用的每页条数（已 clamp） */
  limit: number;
  /** 本页跳过的条数 */
  offset: number;
  /** 本页条目，按队列顺序排列 */
  items: JobSummary[];
}

/** 列表查询参数：字段与 `job_list` 命令参数一一对应。 */
export interface JobQuery {
  /** agent 编号过滤，接受 `2A` / `0x2A` 两种写法，由服务端归一成八位大写 */
  agentId?: string;
  /** request id 过滤，十六进制，服务端会去掉前导零 */
  requestId?: string;
  /** 操作者过滤，子串包含 */
  operator?: string;
  /** 命令行关键字，子串包含 */
  command?: string;
  /** 任务号过滤，子串包含 */
  taskId?: string;
  /** 命令号精确匹配 */
  commandId?: number;
  /** 每页条数，缺省由服务端取 50 */
  limit?: number;
  /** 跳过条数，缺省为 0 */
  offset?: number;
}

/** 非负整数解析：浮点、负数、非数字与溢出都返回 null。 */
function asInteger(value: unknown): number | null {
  if (typeof value === "number" && Number.isInteger(value)) {
    return value;
  }
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value.trim());
    return Number.isInteger(parsed) ? parsed : null;
  }
  return null;
}

/** 字符串字段解析：非字符串或空白串返回 null，供调用方兜底。 */
function asText(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

/** 把分页条数夹到 `[MIN_JOB_PAGE_SIZE, MAX_JOB_PAGE_SIZE]`。 */
function clampLimit(limit: number): number {
  return Math.min(MAX_JOB_PAGE_SIZE, Math.max(MIN_JOB_PAGE_SIZE, limit));
}

/**
 * 解析单条排队任务。
 *
 * agent 编号与 request 编号是条目的身份（后续 `job.show` 也靠它们定位），
 * 任一缺失就丢弃整行，避免页面出现点不开的空壳行；其余字段给出安全默认值。
 */
function parseJobSummary(input: unknown): JobSummary | null {
  if (input === null || typeof input !== "object") return null;
  const record = input as Record<string, unknown>;

  const agentId = asText(record.agent_id);
  const requestId = asText(record.request_id);
  if (agentId === null || requestId === null) return null;

  const commandId = asInteger(record.command_id);
  const payloadSize = asInteger(record.payload_size);
  const operator = asText(record.operator);

  return {
    agentId,
    commandId: commandId === null ? MIN_COMMAND_ID : commandId,
    requestId,
    taskId: asText(record.task_id) ?? "",
    commandLine: asText(record.command_line) ?? "",
    createdAt: asText(record.created_at) ?? "",
    operator,
    payloadSize: payloadSize === null || payloadSize < 0 ? 0 : payloadSize,
  };
}

/** 解析一页排队任务；回执结构不认识时回落成空页，绝不抛异常中断渲染。 */
export function parseJobPage(input: unknown): JobPage {
  if (input === null || typeof input !== "object") {
    return { total: 0, limit: DEFAULT_JOB_PAGE_SIZE, offset: 0, items: [] };
  }
  const record = input as Record<string, unknown>;
  const rawItems = Array.isArray(record.items) ? record.items : [];
  const items = rawItems
    .map(parseJobSummary)
    .filter((item): item is JobSummary => item !== null);

  const total = asInteger(record.total);
  const limit = asInteger(record.limit);
  const offset = asInteger(record.offset);
  return {
    total: total === null || total < 0 ? items.length : total,
    limit: limit === null ? DEFAULT_JOB_PAGE_SIZE : clampLimit(limit),
    offset: offset === null || offset < 0 ? 0 : offset,
    items,
  };
}

/**
 * 把查询对象折成 Tauri 命令参数。
 *
 * 文本先 trim，空白串不下发；数字只在确实是整数时下发。
 * 键名用 camelCase，与 `#[tauri::command]` 的入参名对齐（Tauri 自动转 snake_case）。
 */
export function jobListArgs(query: JobQuery): Record<string, unknown> {
  const args: Record<string, unknown> = {};
  const textKeys: Array<[keyof JobQuery, string]> = [
    ["agentId", "agentId"],
    ["requestId", "requestId"],
    ["operator", "operator"],
    ["command", "command"],
    ["taskId", "taskId"],
  ];
  for (const [sourceKey, argKey] of textKeys) {
    const raw = query[sourceKey];
    if (typeof raw !== "string") continue;
    const trimmed = raw.trim();
    if (trimmed !== "") args[argKey] = trimmed;
  }
  if (typeof query.commandId === "number" && Number.isInteger(query.commandId)) {
    args.commandId = query.commandId;
  }
  if (typeof query.limit === "number" && Number.isInteger(query.limit)) {
    args.limit = query.limit;
  }
  if (typeof query.offset === "number" && Number.isInteger(query.offset)) {
    args.offset = query.offset;
  }
  return args;
}

/** 查询一页排队任务；回执统一走 `parseJobPage`，调用方拿到的永远是完整结构。 */
export async function jobList(query: JobQuery = {}): Promise<JobPage> {
  const raw = await tauriInvoke<unknown>("job_list", jobListArgs(query));
  return parseJobPage(raw);
}