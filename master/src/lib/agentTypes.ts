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

/**
 * `POST /agents/{id}/task` 的请求体：与 Rust `AgentTaskInfo` 一一对应。
 *
 * 字段是否必填由 Rust 侧 serde 属性决定（common/src/operator/agents.rs:104）。
 * `TaskID` / `CommandLine` / `DemonID` / `CommandID` 四个字段没有
 * `#[serde(default)]`，缺 key 会让服务端返回 422 并点名缺失字段，
 * 因此这四个 key 必须始终出现在 JSON 里；但取值能否为空取决于字段：
 *
 * - `TaskID`：可为空串，服务端自动 `next_task_id()` 分配（8 位大写十六进制）。
 * - `CommandLine`：不可为空，就是给 agent 执行的命令行。
 * - `DemonID`：不可为空，服务端会校验与路径参数一致，不一致返回 400。
 * - `CommandID`：**不可为空**，必须是非空十进制数字串，否则 400
 *   `invalid numeric command id`（teamserver/src/websocket/command_enc/mod.rs）。
 *
 * 取值约定与 Rust 参考实现 client-cli/src/commands/agent/exec.rs 完全一致：
 * - 通用 shell 命令用 `4112`（`DemonCommand::CommandProc` = 0x1010 的十进制），
 *   并配 `SubCommand: "create"` + `Args` 五段式载荷；
 * - 截图用 `2510`（`CommandScreenshot`），不配 SubCommand / Args。
 */
export interface AgentTaskRequest {
  /**
   * 任务 id；空串则由服务端自动分配。
   * 解析在 teamserver/src/websocket/command_enc/mod.rs：
   * `u32::from_str_radix(task_id, 16)`，即十六进制口径。
   */
  TaskID: string;
  /** 要执行的命令行，如 `whoami`。 */
  CommandLine: string;
  /** agent id，8 位大写十六进制；服务端会校验与路径参数一致。 */
  DemonID: string;
  /** 命令 id，非空十进制数字串：通用命令 `4112`，截图 `2510`。 */
  CommandID: string;
  /**
   * 原样透传给 agent 的二进制载荷（base64）。
   *
   * 只给「命令体不是命令行」的协议用，例如屏幕流 2590 的单字节动作位。
   * teamserver 的 raw_task_payload 会优先取这个字段；不传时保持原有编码路径。
   */
  PayloadBase64?: string;
  /** 通用 shell 命令固定为 `create`；截图等命令省略。 */
  SubCommand?: string;
  /**
   * `CommandProc` create 的五段式载荷：
   * `{state};{verbose};{piped};{program};{base64(cmd_tail)}`，
   * 详见 common/src/demon/commands.rs 的 format_proc_create_args。
   * 注意 JSON 字段名是 `Args`（对应 Rust 字段 arguments）。
   */
  Args?: string;
  /**
   * 文件系统命令的八段式载荷（仅 `CommandFs` 使用）。
   *
   * 服务端 `encode_fs_payload` 只认 `Arguments` 这个 key（走 `info.arguments`），
   * 与 `CommandProc` 使用的 `Args`（走 `extra`）不是同一个字段，不能混用。
   * 格式见 `buildFileListTask`：`path;explorer;subdirs;files_only;dirs_only;;;`。
   */
  Arguments?: string;
  /** agent 类型，如 `demon` / `specter` / `phantom`。 */
  AgentType?: string;
  /** 任务附带的文本消息。 */
  TaskMessage?: string;
  /** 命令名（`shell` / `ls` / `download` 等）；参考实现不下发，留作扩展。 */
  Command?: string;
}