// AI 运行面板的数据契约：字段与 `ai-core::call_log::CallRecord` 一一对应。
//
// 记录只含元数据（工具名、目标、状态、耗时、结果句柄），不含参数正文与输出正文；
// 因此前端可以安全缓存，不会把命令内容或文件内容留在浏览器里。

/** 一次调用的结果状态，与 Rust 侧 `CallStatus` 的 snake_case 值一致。 */
export type CallStatus = "ok" | "error";

/** 一条工具调用记录。 */
export interface ApiCallRecord {
  /** 调用主键，`call_` + 24 位十六进制。 */
  call_id: string;
  /** 工具名，例如 `agent_exec`。 */
  tool: string;
  /** 关联 agent；不是 agent 级工具时省略。 */
  agent_id?: string;
  /** 主目标：agent / 监听器 / 审批单 / 结果句柄；无目标时为空串。 */
  target: string;
  /** 策略风险级别：read / confirm / danger；未知工具为 unknown。 */
  risk: string;
  /** 是否写工具。 */
  write: boolean;
  /** 结果状态。 */
  status: CallStatus | string;
  /** 失败时的稳定错误码，例如 POLICY_DENIED。 */
  error_code?: string;
  /** 耗时，单位毫秒。 */
  duration_ms: number;
  /** 外置结果句柄；没有外置时省略。 */
  result_handle?: string;
  /** 结果是否被截断。 */
  truncated: boolean;
  /** 发起调用的操作员。 */
  operator: string;
  /** MCP 进程会话 ID。 */
  session_id: string;
  /** 创建时间（Unix 秒）。 */
  created_unix: number;
  /** 创建时间（RFC3339）。 */
  created_at: string;
}

/** 调用列表命令输出。 */
export interface CallListResult {
  /** 调用记录文件绝对路径。 */
  store: string;
  /** 本次返回条数。 */
  total: number;
  /** 最新在前的记录。 */
  items: ApiCallRecord[];
}

/** 外置结果的一页。 */
export interface ResultPage {
  /** 规范化后的结果句柄。 */
  handle: string;
  /** 本页文本；保证是完整 UTF-8。 */
  content: string;
  /** 本页起始字节偏移。 */
  offset: number;
  /** 下一页起始偏移。 */
  next_offset: number;
  /** 是否已到末尾。 */
  eof: boolean;
  /** 结果总字节数。 */
  total_bytes: number;
  /** 结果全文 SHA-256。 */
  sha256: string;
  /** 分页模式：bytes / lines。 */
  mode: string;
}

/** 面板配置。 */
export interface AiConfig {
  /** 写工具总开关；false 时面板隐藏写调用记录。 */
  write_tools: boolean;
}
