//! 会话详情抽屉的真实数据动作。
//!
//! 这一层只做三件事：
//! 1. 把 teamserver 的 REST 接口封装成可注入 gateway 的纯函数，便于单测；
//! 2. 把 agent 返回的文本表格解析成结构化行，供弹窗渲染；
//! 3. 统一「下发任务 → 轮询输出 → 超时」的等待语义，避免每个弹窗各写一套。
//!
//! 数据来源（证据）：
//! - 审计：`GET /api/v1/audit?agent_id=...`（teamserver/src/api/audit.rs）
//! - 任务：`POST /api/v1/agents/{id}/task`（teamserver/src/api/agents/tasking.rs）
//! - 输出：`GET /api/v1/agents/{id}/output?since=...`（teamserver/src/api/agents/read.rs）
//! - 结束：`DELETE /api/v1/agents/{id}`（teamserver/src/api/agents/lifecycle.rs）
import {
  defaultAgentGateway,
  fetchAgentOutputWith,
  sendAgentTaskWith,
  type AgentGateway,
} from "./agentApi.ts";
import type { AgentOutputEntry, AgentTaskRequest } from "./agentTypes.ts";
import type { AuditPage } from "./auditTypes.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";

/** teamserver agent 接口前缀。 */
const AGENTS_PATH = "/api/v1/agents";

/** teamserver 审计接口路径。 */
const AUDIT_PATH = "/api/v1/audit";

/** 抽屉「最近活动」展示条数；取 5 条，足够看清最近几次心跳与操作。 */
export const AUDIT_PAGE_SIZE = 5;

/** 任务输出轮询间隔，单位毫秒；与交互终端保持一致。 */
export const TASK_POLL_INTERVAL_MS = 1500;

/** 单次任务等待上限，单位毫秒；超时后明确提示，绝不假装成功。 */
export const TASK_TIMEOUT_MS = 20_000;

/**
 * 进程列表命令 id：`DemonCommand::CommandProc` = 0x0C 的十进制 12。
 *
 * 注意：这与交互终端使用的 `CommandProc create`（4112）不是同一条命令。
 * `ps` 是「列出进程」，`create` 才是「创建进程执行命令行」。
 */
const COMMAND_PROC_LIST_ID = "12";

/**
 * 文件系统命令 id：`DemonCommand::CommandFs` = 0x0F 的十进制 15。
 */
const COMMAND_FS_ID = "15";

/**
 * `CommandFs / Dir` 的固定开关段。
 *
 * 服务端按 `;` 切成 8 段：`path;explorer;subdirs;files_only;dirs_only;starts;contains;ends`。
 * 这里全部取 false / 空串，即「列出目录全部内容、不做过滤」。
 */
const FS_DIR_FLAGS = "false;false;false;false;;;";

/** 进程表名称列固定宽度：服务端按 36 字符对齐输出（见 dispatch/process.rs）。 */
const PROCESS_NAME_WIDTH = 36;

/** 目录表修改时间列宽度：`dd/mm/yyyy  hh:mm` 共 17 字符。 */
const DIR_MODIFIED_WIDTH = 17;

/** 目录表类型列起点与宽度：`<DIR>` 占 5 字符。 */
const DIR_TYPE_START = 21;
const DIR_TYPE_WIDTH = 5;

/** 目录表大小列起点与宽度：`byte_count` 结果占 12 字符。 */
const DIR_SIZE_START = 28;
const DIR_SIZE_WIDTH = 12;

/** 目录表名称列起点：前面固定 43 字符（17 + 4 + 5 + 2 + 12 + 3）。 */
const DIR_NAME_START = 43;

/** 毫秒与秒的换算基数，用于把超时毫秒转成人类可读秒数。 */
const MS_PER_SECOND = 1000;

/** 等待 agent 回应超时；单独成类，界面据此给出「休眠/未实现」提示。 */
export class AgentTaskTimeoutError extends Error {
  /** 本次等待使用的超时毫秒数，便于界面显示具体秒数。 */
  readonly timeoutMs: number;

  constructor(timeoutMs: number) {
    super(`等待 agent 回应超时（${timeoutMs / MS_PER_SECOND} 秒）`);
    this.name = "AgentTaskTimeoutError";
    this.timeoutMs = timeoutMs;
  }
}

/** 进程列表的一行。字段全部保留服务端文本，前端不做二次推断。 */
export interface ProcessRow {
  /** 进程名；可能包含空格（如 `[System Process]`）。 */
  name: string;
  /** 进程 id。 */
  pid: string;
  /** 父进程 id。 */
  ppid: string;
  /** 会话号。 */
  session: string;
  /** 架构，如 `x64`。 */
  arch: string;
  /** 线程数。 */
  threads: string;
  /** 运行用户；服务端没给时为空串。 */
  user: string;
}

/** 目录列表的一项。 */
export interface DirectoryEntry {
  /** 文件或目录名。 */
  name: string;
  /** true=目录，false=文件。 */
  isDir: boolean;
  /** 服务端格式化后的大小文本；目录为空串。 */
  size: string;
  /** 服务端格式化后的修改时间文本，`dd/mm/yyyy  hh:mm`。 */
  modified: string;
}

/** 目录列表解析结果。 */
export interface DirectoryListing {
  /** 服务端回报的绝对路径；解析不到时为 null。 */
  path: string | null;
  /** 目录项；空数组表示目录为空。 */
  entries: DirectoryEntry[];
}

/** 结束会话接口的响应体；两种模式字段不同，因此都设为可选。 */
export interface AgentKillResult {
  /** agent id，8 位大写十六进制。 */
  agent_id: string;
  /** 优雅退出时返回的任务 id。 */
  task_id?: string;
  /** 优雅退出时实际入队的作业数。 */
  queued_jobs?: number;
  /** 强制结束或只注销时返回 true。 */
  deregistered?: boolean;
}

/** 等待任务输出的可调参数；测试通过 now/sleep 注入假时钟，避免真实等待。 */
export interface AwaitTaskOptions {
  /** 超时毫秒数，默认 `TASK_TIMEOUT_MS`。 */
  timeoutMs?: number;
  /** 轮询间隔毫秒数，默认 `TASK_POLL_INTERVAL_MS`。 */
  pollIntervalMs?: number;
  /** 起始游标；省略时由 `runTaskAndAwaitWith` 先取当前最新行号。 */
  since?: number;
  /** 当前时间函数，默认 `Date.now`。 */
  now?: () => number;
  /** 等待函数，默认 `setTimeout`。 */
  sleep?: (ms: number) => Promise<void>;
}

/** 默认等待实现：把 setTimeout 包成 Promise。 */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 把 agent id 转成服务端要求的 8 位大写十六进制。 */
function demonId(agentId: string): string {
  return agentId.toUpperCase();
}

/**
 * 构造「进程列表」任务。
 *
 * 请求体与已实测成功的 REST 调用逐字段一致：
 * `{"TaskID":"","CommandID":"12","CommandLine":"ps","Command":"ps","DemonID":"..."}`。
 */
export function buildProcessListTask(agentId: string): AgentTaskRequest {
  return {
    TaskID: "",
    CommandID: COMMAND_PROC_LIST_ID,
    CommandLine: "ps",
    Command: "ps",
    DemonID: demonId(agentId),
  };
}

/**
 * 构造「列出目录」任务。
 *
 * @param agentId agent id
 * @param path 目标目录；空串按 `.`（agent 当前目录）处理
 *
 * 说明：文件系统协议用分号分隔字段且没有转义机制，路径里含分号会被
 * 服务端切成错误的段数，因此这里直接拒绝并给出明确错误。
 */
export function buildFileListTask(agentId: string, path: string): AgentTaskRequest {
  const target = path.trim() || ".";
  if (target.includes(";")) {
    throw new Error("路径包含分号，文件系统协议无法编码该路径");
  }
  return {
    TaskID: "",
    CommandID: COMMAND_FS_ID,
    CommandLine: `ls ${target}`,
    Command: "fs",
    SubCommand: "dir",
    Arguments: `${target};${FS_DIR_FLAGS}`,
    DemonID: demonId(agentId),
  };
}

/**
 * 拉取指定 agent 的审计记录（可注入 gateway）。
 *
 * @param gateway 网络实现
 * @param agentId agent 短 id；服务端接受大小写十六进制
 * @param limit 条数，默认 5
 */
export async function fetchAgentAuditWith(
  gateway: AgentGateway,
  agentId: string,
  limit: number = AUDIT_PAGE_SIZE,
): Promise<AuditPage> {
  const params = new URLSearchParams();
  params.set("agent_id", agentId);
  params.set("limit", String(limit));
  params.set("offset", "0");
  const text = await gateway.send("GET", `${AUDIT_PATH}?${params.toString()}`);
  const page = JSON.parse(text) as AuditPage;
  if (!page || !Array.isArray(page.items)) {
    throw new Error("审计接口返回格式异常：期望 items 数组");
  }
  return page;
}

/** 生产环境封装：拉取指定 agent 的审计记录。 */
export function fetchAgentAudit(
  agentId: string,
  limit: number = AUDIT_PAGE_SIZE,
): Promise<AuditPage> {
  return fetchAgentAuditWith(defaultAgentGateway, agentId, limit);
}

/**
 * 取当前 agent 输出表的最大行号。
 *
 * 用途：下发任务前先记下游标，之后只轮询新产生的行，
 * 避免把历史输出（可能几百条）整段拉回来再过滤。
 */
export async function latestOutputCursorWith(
  gateway: AgentGateway,
  agentId: string,
): Promise<number> {
  const page = await fetchAgentOutputWith(gateway, agentId);
  let maxId = 0;
  for (const entry of page.entries) {
    if (entry.id > maxId) maxId = entry.id;
  }
  return maxId;
}

/** 判断一条输出是否是本次任务的有效结果（忽略只有命令回显、output 为空的行）。 */
function isMeaningfulOutput(entry: AgentOutputEntry): boolean {
  const type = entry.response_type.toUpperCase();
  if (type.includes("ERROR") || type.includes("EXIT")) return true;
  return entry.output.trim().length > 0;
}

/** 判断一条输出是否是终止信号（错误或退出），收到后不必再等分片。 */
function isTerminalOutput(entry: AgentOutputEntry): boolean {
  const type = entry.response_type.toUpperCase();
  return type.includes("ERROR") || type.includes("EXIT");
}

/**
 * 轮询输出，直到出现指定 task id 的有效结果或超时。
 *
 * 行为细节：
 * - 只收集 `task_id` 完全匹配的条目，其他命令的输出不会串进来；
 * - 命令回显（有 command_line、output 为空）不算结果，继续等；
 * - 普通结果会再多等一轮，合并可能分片到达的后续行；
 * - 错误/退出立即返回；
 * - 超时抛 `AgentTaskTimeoutError`，由界面显示「agent 未响应」。
 */
export async function awaitTaskOutputWith(
  gateway: AgentGateway,
  agentId: string,
  taskId: string,
  options: AwaitTaskOptions = {},
): Promise<AgentOutputEntry[]> {
  const timeoutMs = options.timeoutMs ?? TASK_TIMEOUT_MS;
  const pollIntervalMs = options.pollIntervalMs ?? TASK_POLL_INTERVAL_MS;
  const now = options.now ?? Date.now;
  const sleep = options.sleep ?? defaultSleep;
  const deadline = now() + timeoutMs;

  let cursor = options.since;
  const matched: AgentOutputEntry[] = [];
  // 已经收到过一次有效结果：下一轮直接收口，不再无限等分片。
  let settled = false;

  while (true) {
    const page = await fetchAgentOutputWith(gateway, agentId, cursor);
    for (const entry of page.entries) {
      if (entry.id > (cursor ?? -1)) cursor = entry.id;
      if (entry.task_id === taskId) matched.push(entry);
    }

    const meaningful = matched.filter(isMeaningfulOutput);
    if (meaningful.length > 0) {
      if (meaningful.some(isTerminalOutput) || settled) return meaningful;
      settled = true;
    }

    if (now() >= deadline) {
      throw new AgentTaskTimeoutError(timeoutMs);
    }
    await sleep(pollIntervalMs);
  }
}

/** 下发任务并等待结果；返回任务 id 与匹配到的输出条目。 */
export async function runTaskAndAwaitWith(
  gateway: AgentGateway,
  agentId: string,
  body: AgentTaskRequest,
  options: AwaitTaskOptions = {},
): Promise<{ taskId: string; entries: AgentOutputEntry[] }> {
  // 先取基线游标，再下发，避免把历史输出当成这次任务的结果。
  const since = options.since ?? (await latestOutputCursorWith(gateway, agentId));
  const queued = await sendAgentTaskWith(gateway, agentId, body);
  const entries = await awaitTaskOutputWith(gateway, agentId, queued.task_id, {
    ...options,
    since,
  });
  return { taskId: queued.task_id, entries };
}

/** 从输出条目里提取正文；若 agent 明确返回错误，抛出可读错误。 */
function extractText(entries: AgentOutputEntry[]): string {
  const errorEntry = entries.find((entry) =>
    entry.response_type.toUpperCase().includes("ERROR"),
  );
  if (errorEntry) {
    const detail = errorEntry.output.trim() || errorEntry.message.trim();
    throw new Error(detail || "agent 返回错误");
  }
  return entries
    .map((entry) => entry.output.trim())
    .filter((text) => text.length > 0)
    .join("\n");
}

/** 生产环境：下发进程列表并返回解析后的行。 */
export async function runProcessList(
  agentId: string,
  options?: AwaitTaskOptions,
): Promise<ProcessRow[]> {
  return runProcessListWith(defaultAgentGateway, agentId, options);
}

/** 可注入 gateway 的进程列表实现。 */
export async function runProcessListWith(
  gateway: AgentGateway,
  agentId: string,
  options?: AwaitTaskOptions,
): Promise<ProcessRow[]> {
  const { entries } = await runTaskAndAwaitWith(
    gateway,
    agentId,
    buildProcessListTask(agentId),
    options,
  );
  return parseProcessTable(extractText(entries));
}

/** 生产环境：下发目录列举并返回解析后的目录。 */
export async function runFileList(
  agentId: string,
  path: string,
  options?: AwaitTaskOptions,
): Promise<DirectoryListing> {
  return runFileListWith(defaultAgentGateway, agentId, path, options);
}

/** 可注入 gateway 的目录列举实现。 */
export async function runFileListWith(
  gateway: AgentGateway,
  agentId: string,
  path: string,
  options?: AwaitTaskOptions,
): Promise<DirectoryListing> {
  const { entries } = await runTaskAndAwaitWith(
    gateway,
    agentId,
    buildFileListTask(agentId, path),
    options,
  );
  return parseDirectoryTable(extractText(entries));
}

/**
 * 解析 `ps` 的文本表格。
 *
 * 服务端输出示例（节选）：
 * ```text
 *  Name                                PID    PPID   Session   Arch    Threads   User
 *  ----                                ---    ----   -------   ----    -------   ----
 *  specter.exe                         9488   13700  0         x64     2
 * ```
 * 名称列固定 36 字符，剩余列按空白切分。
 */
export function parseProcessTable(text: string): ProcessRow[] {
  const lines = text.split(/\r?\n/);
  const hasHeader = lines.some((line) => /^\s*Name\s+PID\s+PPID/i.test(line));
  const rows: ProcessRow[] = [];

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    // 表头与分隔线跳过；没有表头时按纯数据解析。
    if (/^\s*Name\s+PID\s+PPID/i.test(line)) continue;
    if (/^-+(\s+-+)+$/.test(trimmed)) continue;
    if (!hasHeader && !/^\S/.test(line)) continue;

    const name = line.slice(0, PROCESS_NAME_WIDTH).trim();
    const rest = line.slice(PROCESS_NAME_WIDTH).trim();
    const columns = rest.split(/\s+/);
    // 至少要有 PID / PPID / Session / Arch / Threads 五列，且 PID 必须是数字。
    if (!name || columns.length < 5 || !/^\d+$/.test(columns[0])) continue;

    rows.push({
      name,
      pid: columns[0],
      ppid: columns[1],
      session: columns[2],
      arch: columns[3],
      threads: columns[4],
      user: columns.slice(5).join(" "),
    });
  }
  return rows;
}

/** 解析单行目录项；格式不匹配时返回 null。 */
function parseDirectoryLine(line: string): DirectoryEntry | null {
  const modified = line.slice(0, DIR_MODIFIED_WIDTH).trim();
  // 修改时间必须形如 `07/15/2026  14:03`，否则不是目录项行。
  if (!/^\d{2}\/\d{2}\/\d{4}\s+\d{2}:\d{2}$/.test(modified)) return null;

  const typeText = line
    .slice(DIR_TYPE_START, DIR_TYPE_START + DIR_TYPE_WIDTH)
    .trim();
  const size = line.slice(DIR_SIZE_START, DIR_SIZE_START + DIR_SIZE_WIDTH).trim();
  const name = line.slice(DIR_NAME_START).trim();
  if (!name) return null;

  return { name, isDir: typeText === "<DIR>", size, modified };
}

/**
 * 解析 `CommandFs / Dir` 的文本列表。
 *
 * 服务端非 explorer 模式格式（teamserver/src/dispatch/filesystem/directory.rs）：
 * ```text
 *  Directory of C:\Windows
 *
 * 07/15/2026  14:03    <DIR>                    System32
 * 07/15/2026  14:03          12345           notepad.exe
 *               2 File(s)     12345 bytes
 *               1 Folder(s)
 * ```
 * 没有文件时只返回 `No file or folder was found`。
 */
export function parseDirectoryTable(text: string): DirectoryListing {
  const lines = text.split(/\r?\n/);
  let path: string | null = null;
  const entries: DirectoryEntry[] = [];

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (trimmed.startsWith("Directory of ")) {
      path = trimmed.slice("Directory of ".length).trim();
      continue;
    }
    // 汇总行与空目录提示不是目录项。
    if (/^\d+\s+File\(s\)/.test(trimmed)) continue;
    if (/^\d+\s+Folder\(s\)/.test(trimmed)) continue;
    if (trimmed === "No file or folder was found") continue;

    const entry = parseDirectoryLine(line);
    if (entry) entries.push(entry);
  }

  return { path, entries };
}

/**
 * 拼接远程路径。
 *
 * 分隔符按 base 推断：含反斜杠或盘符的按 Windows 处理，其余按 POSIX 处理。
 */
export function joinRemotePath(base: string, name: string): string {
  const trimmed = base.trim() || ".";
  const separator = trimmed.includes("\\") || /^[A-Za-z]:/.test(trimmed) ? "\\" : "/";
  if (trimmed.endsWith("\\") || trimmed.endsWith("/")) {
    return `${trimmed}${name}`;
  }
  return `${trimmed}${separator}${name}`;
}

/**
 * 取远程路径的上一级。
 *
 * 处理三个边界：盘符根 `C:\` 保持不变、POSIX 根 `/` 保持不变、
 * 相对路径没有父级时原样返回。
 */
export function parentRemotePath(path: string): string {
  const trimmed = path.trim();
  if (!trimmed || trimmed === "." || trimmed === "..") return trimmed || ".";

  // 纯分隔符表示根目录：POSIX 根 `/` 与 Windows 盘符根都要原样保留。
  if (/^[\\/]+$/.test(trimmed)) return trimmed.startsWith("/") ? "/" : "\\";

  // 去掉末尾分隔符，避免 `C:\Windows\` 取父级时得到 `C:\Windows`。
  const normalized = trimmed.replace(/[\\/]+$/, "");
  if (/^[A-Za-z]:$/.test(normalized)) return `${normalized}\\`;
  if (normalized === "/") return "/";

  const slashIndex = Math.max(
    normalized.lastIndexOf("\\"),
    normalized.lastIndexOf("/"),
  );
  if (slashIndex < 0) return normalized;
  if (slashIndex === 0) return "/";

  const parent = normalized.slice(0, slashIndex);
  if (/^[A-Za-z]:$/.test(parent)) return `${parent}\\`;
  return parent || "/";
}

/**
 * 结束会话（可注入 gateway）。
 *
 * @param gateway 网络实现
 * @param agentId agent id
 * @param force true=强制 kill 并立即移除注册表；false=下发 CommandExit 等待 agent 自行退出
 */
export async function killAgentWith(
  gateway: AgentGateway,
  agentId: string,
  force: boolean,
): Promise<AgentKillResult> {
  const suffix = force ? "?force=true" : "";
  const path = `${AGENTS_PATH}/${encodeURIComponent(agentId)}${suffix}`;
  const text = await gateway.send("DELETE", path);
  if (!text.trim()) {
    // 204 之类空响应：返回一个最小结果，调用方仍可提示成功。
    return { agent_id: agentId.toUpperCase() };
  }
  return JSON.parse(text) as AgentKillResult;
}

/** 生产环境封装：结束会话。 */
export function killAgent(agentId: string, force: boolean): Promise<AgentKillResult> {
  return killAgentWith(defaultAgentGateway, agentId, force);
}

/**
 * 把任务错误翻译成界面可读文案。
 *
 * 超时单独处理：明确告诉操作员「agent 没回应」，而不是显示一串英文堆栈。
 */
export function describeAgentTaskError(error: unknown): string {
  if (error instanceof AgentTaskTimeoutError) {
    return `等待 ${error.timeoutMs / MS_PER_SECOND} 秒仍未收到 agent 回应。会话可能处于休眠，或当前 agent 未实现该命令。`;
  }
  const detail = parseHttpError(error);
  if (detail.code === "agent_not_found") {
    return "Agent 已离线或不存在，请刷新会话列表后重试。";
  }
  return httpStatusMessage(detail.status) ?? detail.message;
}