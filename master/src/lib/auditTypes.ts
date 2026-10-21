// 审计日志与会话活动的类型定义：字段与 teamserver REST 响应一一对应。
//
// 两个接口都按 id 从新到旧返回；页面只读，不提供修改审计记录的能力。

/** 审计结果状态；teamserver 只返回这两种值。 */
export type AuditResultStatus = "success" | "failure";

/** `GET /api/v1/audit` 返回的一条审计记录。 */
export interface AuditRecord {
  /** 审计表主键，越大表示越新 */
  id: number;
  /** 执行动作的主体：操作员名或 teamserver 系统标识 */
  actor: string;
  /** 机器可读的动作名，例如 agent.checkin、operator.login */
  action: string;
  /** 被操作对象的类型，例如 agent、listener、operator */
  target_kind: string;
  /** 被操作对象的标识；可能为空 */
  target_id: string | null;
  /** 关联 agent 的 8 位大写十六进制 id；非 agent 动作为空 */
  agent_id: string | null;
  /** 关联命令名；没有命令时为空 */
  command: string | null;
  /** 结构化附加参数，内容由具体动作决定 */
  parameters: unknown;
  /** 动作结果 */
  result_status: AuditResultStatus;
  /** 发生时间，RFC 3339 字符串 */
  occurred_at: string;
}

/** `GET /api/v1/audit` 的分页响应。 */
export interface AuditPage {
  /** 符合筛选条件的总条数 */
  total: number;
  /** 本页请求的条数上限 */
  limit: number;
  /** 本页跳过的条数 */
  offset: number;
  /** 当前页记录 */
  items: AuditRecord[];
}

/** 审计列表查询条件；空字符串表示不筛选。 */
export interface AuditQuery {
  /** 执行主体模糊匹配 */
  actor: string;
  /** 动作名模糊匹配 */
  action: string;
  /** 结果筛选；空字符串表示全部 */
  resultStatus: "" | AuditResultStatus;
  /** 每页条数 */
  limit: number;
  /** 跳过的条数 */
  offset: number;
}

/** `GET /api/v1/session-activity` 返回的一条操作员会话活动。 */
export interface SessionActivityRecord {
  /** 审计表主键，越大表示越新 */
  id: number;
  /** 操作员用户名 */
  operator: string;
  /** 活动名，例如 connect、disconnect、session_timeout */
  activity: string;
  /** 结构化附加参数，例如 connection_id、kind */
  parameters: unknown;
  /** 活动结果 */
  result_status: AuditResultStatus;
  /** 发生时间，RFC 3339 字符串 */
  occurred_at: string;
}

/** `GET /api/v1/session-activity` 的分页响应。 */
export interface SessionActivityPage {
  /** 符合筛选条件的总条数 */
  total: number;
  /** 本页请求的条数上限 */
  limit: number;
  /** 本页跳过的条数 */
  offset: number;
  /** 当前页记录 */
  items: SessionActivityRecord[];
}

/** 会话活动查询条件；空字符串表示不筛选。 */
export interface SessionActivityQuery {
  /** 操作员模糊匹配 */
  operator: string;
  /** 活动名模糊匹配 */
  activity: string;
  /** 每页条数 */
  limit: number;
  /** 跳过的条数 */
  offset: number;
}

/** `DELETE /api/v1/audit/purge` 的成功响应。 */
export interface AuditPurgeResponse {
  /** 实际删除的记录数 */
  deleted: number;
  /** 本次清理使用的截止时间，RFC 3339 字符串 */
  cutoff: string;
}