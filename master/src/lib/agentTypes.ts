//! 交互终端与 agent 操作的领域类型（前端侧）。
//!
//! 字段名与 teamserver REST 响应严格一致：
//! - `AgentTaskQueuedResponse` 见 teamserver/src/api/agents/mod.rs:33
//! - `AgentOutputPage` / `AgentOutputEntry` 见 teamserver/src/api/agents/read.rs:135/166
//! - `AgentTaskInfo` 请求体字段见 common/src/operator/agents.rs:104（大驼峰）

/** `POST /agents/{id}/task` 的 202 响应体。 */
export interface AgentTaskQueued {
  /** Agent id，8 位大写十六进制（如 `A1B2C3D4`）。 */
  agent_id: string;
  /** teamserver 生成的任务 id（调用方不传 TaskID 时自动分配）。 */
  task_id: string;
  /** 实际入队的作业条数（ pivots 展开后可能大于 1）。 */
  queued_jobs: number;
}

/** `GET /agents/{id}/output` 返回的单条输出。 */
export interface AgentOutputEntry {
  /** 数据库行号，用作轮询游标（严格大于该值的行才会返回）。 */
  id: number;
  /** 任务 id，未知时为 null。 */
  task_id: string | null;
  /** 回调命令 id。 */
  command_id: number;
  /** 请求 id。 */
  request_id: number;
  /** 响应类型标签（如 `OUTPUT` / `ERROR` / `EXIT`）。 */
  response_type: string;
  /** 人类可读状态文本。 */
  message: string;
  /** agent 原始输出。 */
  output: string;
  /** 触发该输出的命令行，已知时存在。 */
  command_line: string | null;
  /** 下发该命令的操作员名，已知时存在。 */
  operator: string | null;
  /** 响应时间戳字符串。 */
  received_at: string;
  /** agent 上报的进程退出码；仅 Specter/Phantom 的 shell 回调有，其余为 null。 */
  exit_code: number | null;
}

/** `GET /agents/{id}/output` 的分页响应体。 */
export interface AgentOutputPage {
  /** 本次返回的条目数。 */
  total: number;
  /** 按入库顺序排列的输出条目。 */
  entries: AgentOutputEntry[];
}

/** `POST /agents/{id}/task` 的请求体：与 Rust `AgentTaskInfo` 一一对应。 */
export interface AgentTaskRequest {
  /** 任务 id；留空由服务端分配（推荐，避免前端时钟/随机源差异）。 */
  TaskID?: string;
  /** 要执行的命令行，如 `shell whoami`。 */
  CommandLine: string;
  /** agent id，8 位大写十六进制；服务端会校验与路径参数一致。 */
  DemonID: string;
  /** 命令 id（回调里用于区分命令类别），未知可留空。 */
  CommandID?: string;
  /** agent 类型，如 `demon` / `specter` / `phantom`。 */
  AgentType?: string;
  /** 任务附带的文本消息。 */
  TaskMessage?: string;
  /** 命令名（`shell` / `ls` / `download` 等）。 */
  Command?: string;
  /** 子命令。 */
  SubCommand?: string;
  /** 命令参数。 */
  Arguments?: string;
}
