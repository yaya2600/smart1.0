// AI 审批面板的数据契约：字段与 `ai-core::approval::Approval::public_json` 对齐。
//
// `consent_token` 只出现在批准成功的响应里，且只展示一次；本文件不把它写进
// 任何持久化结构，避免 token 被 localStorage 或日志意外留存。

/** 审批状态，与服务端 snake_case 字符串一一对应。 */
export type ApprovalStatus =
  | "pending"
  | "approved"
  | "denied"
  | "expired"
  | "used"
  | "unknown"
  | "executing";

/** 风险级别：read=只读、confirm=需人工确认、danger=高危且必须精确输入目标。 */
export type ApprovalRisk = "read" | "confirm" | "danger";

/** 一条审批记录；可选字段在审批库未提供时完全省略。 */
export interface ApiApproval {
  /** 审批主键。 */
  approval_id: string;
  /** 工具名，例如 agent_kill。 */
  tool: string;
  /** 风险级别。 */
  risk: ApprovalRisk | string;
  /** 规范化参数 SHA-256。 */
  args_sha256: string;
  /** 原始参数；用于人工核对写操作细节。 */
  args: Record<string, unknown>;
  /** 面向人的摘要。 */
  summary: string;
  /** 发起调用的操作员。 */
  operator: string;
  /** MCP 进程会话 ID。 */
  session_id: string;
  /** 当前状态。 */
  status: ApprovalStatus | string;
  /** 创建时间（RFC3339）。 */
  created_at: string;
  /** 创建时间（Unix 秒）。 */
  created_unix: number;
  /** 过期时间（Unix 秒）。 */
  expires_unix: number;
  /** 关联 agent。 */
  agent_id?: string;
  /** 危险操作需要精确确认的目标。 */
  target?: string;
  /** 决策时间（Unix 秒）。 */
  decided_unix?: number;
  /** 成功执行时间（Unix 秒）。 */
  used_unix?: number;
  /** 拒绝原因或批准备注。 */
  reason?: string;
  /** 非终态的 RFC3339 过期时间。 */
  expires_at?: string;
}

/** 列表命令输出。 */
export interface ApprovalListResult {
  /** 审批库绝对路径。 */
  store: string;
  /** 本次返回条数。 */
  total: number;
  /** 已按创建时间倒序排列的记录。 */
  items: ApiApproval[];
}

/** 详情命令输出。 */
export interface ApprovalShowResult {
  /** 审批库绝对路径。 */
  store: string;
  /** 单条审批。 */
  approval: ApiApproval;
}

/** 批准/拒绝命令输出；`consent_token` 仅批准成功时存在。 */
export interface ApprovalDecisionResult {
  /** 审批库绝对路径。 */
  store: string;
  /** 决策后的审批记录。 */
  approval: ApiApproval;
  /** 一次性授权 token，只显示一次。 */
  consent_token?: string;
}

/** 稳定错误码提示；未知错误也归入通用失败。 */
export interface ApprovalErrorInfo {
  /** 机器可读错误码，例如 APPROVAL_EXPIRED。 */
  code: string;
  /** 人类可读说明。 */
  message: string;
}