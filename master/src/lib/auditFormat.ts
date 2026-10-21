// 审计展示辅助：把 teamserver 的机器可读字段翻译成表格与详情需要的文案。
//
// 原始动作名始终保留在副文案和详情中，中文标签只用于快速浏览，不能替代原始值。
import { formatDateTime, formatRelativeTime } from "./timeFormat";
import type { AuditRecord, AuditResultStatus } from "./auditTypes";

/** 空值统一占位符，避免表格出现空白单元格。 */
export const EMPTY_TEXT = "—";

/** 参数摘要最多展示的键数量；超出部分用省略计数表示。 */
const MAX_SUMMARY_KEYS = 4;

/** 动作名 → 中文标签；未收录的动作直接显示原始动作名。 */
const ACTION_LABELS: Record<string, string> = {
  "agent.checkin": "Agent 上线",
  "agent.register": "Agent 注册",
  "agent.dead": "Agent 失效",
  "agent.task": "Agent 任务",
  "agent.kill": "结束会话",
  "listener.create": "创建监听器",
  "listener.update": "更新监听器",
  "listener.delete": "删除监听器",
  "listener.start": "启动监听器",
  "listener.stop": "停止监听器",
  "listener.set_access": "设置监听器权限",
  "listener.tls_cert_reload": "重载 TLS 证书",
  "operator.chat": "操作员聊天",
  "operator.connect": "操作员连接",
  "operator.disconnect": "操作员断开",
  "operator.create": "创建操作员",
  "operator.delete": "删除操作员",
  "operator.local_exec": "本地命令执行",
  "operator.login": "操作员登录",
  "operator.logout": "操作员登出",
  "operator.permission_denied": "权限拒绝",
  "operator.session_timeout": "会话超时",
  "operator.set_agent_groups": "设置 Agent 分组",
  "operator.update_role": "修改操作员角色",
  "payload.build": "构建载荷",
  "profile.show": "查看配置",
  "credential.ingest": "导入凭证",
  "audit.purge": "清理审计日志",
};

/** 会话活动名 → 中文标签。 */
const ACTIVITY_LABELS: Record<string, string> = {
  connect: "连接",
  disconnect: "断开",
  login: "登录",
  logout: "登出",
  session_timeout: "会话超时",
};

/** 审计动作建议列表：筛选框 datalist 使用，来源与中文标签映射一致。 */
export const AUDIT_ACTION_SUGGESTIONS: string[] = Object.keys(ACTION_LABELS);

/** 会话活动可选项：teamserver 只产生这些固定活动名。 */
export const SESSION_ACTIVITY_OPTIONS: string[] = Object.keys(ACTIVITY_LABELS);
/** 结果状态 → 中文标签。 */
export function auditResultLabel(status: AuditResultStatus): string {
  return status === "success" ? "成功" : "失败";
}

/** 结果状态 → 胶囊样式类。 */
export function auditResultClass(status: AuditResultStatus): string {
  return status === "success" ? "is-success" : "is-failure";
}

/** 动作名 → 中文标签；未收录时返回原始动作名。 */
export function auditActionLabel(action: string): string {
  return ACTION_LABELS[action] ?? action;
}

/** 会话活动名 → 中文标签；未收录时返回原始活动名。 */
export function sessionActivityLabel(activity: string): string {
  return ACTIVITY_LABELS[activity] ?? activity;
}

/** 执行主体角色：teamserver 是系统进程，其余按操作员展示。 */
export function auditActorRole(actor: string): string {
  const trimmed = actor.trim();
  if (!trimmed) return "未知主体";
  return trimmed === "teamserver" ? "系统" : "操作员";
}

/** 对象主标识：优先 target_id，其次 agent_id，都没有时显示占位符。 */
export function auditTargetLabel(record: AuditRecord): string {
  return record.target_id?.trim() || record.agent_id?.trim() || EMPTY_TEXT;
}

/** 对象副文案：对象类型，并在存在 agent 关联时补充 agent id。 */
export function auditTargetDetail(record: AuditRecord): string {
  const kind = record.target_kind?.trim() || "未知对象";
  const agentId = record.agent_id?.trim();
  if (agentId && agentId !== record.target_id?.trim()) {
    return `${kind} · Agent ${agentId}`;
  }
  return kind;
}

/** 命令主文案；没有命令时显示占位符。 */
export function auditCommandLabel(record: AuditRecord): string {
  return record.command?.trim() || EMPTY_TEXT;
}

/** 发生时间主文案：本地绝对时间。 */
export function auditOccurredAt(record: { occurred_at: string }): string {
  return formatDateTime(record.occurred_at);
}

/** 发生时间副文案：相对时间。 */
export function auditOccurredAgo(record: { occurred_at: string }): string {
  return formatRelativeTime(record.occurred_at);
}

/** 把单个参数值转成一行文本。 */
function parameterValueText(value: unknown): string {
  if (value === null) return "null";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  try {
    return JSON.stringify(value) ?? String(value);
  } catch {
    return String(value);
  }
}

/**
 * 参数摘要：用于表格单行展示，完整内容在详情抽屉中查看。
 *
 * @param value 后端返回的任意 JSON 参数
 * @returns `key=value · key=value` 形式的一行摘要
 */
export function auditParameterSummary(value: unknown): string {
  if (value === null || value === undefined) return "无参数";
  if (typeof value !== "object") return parameterValueText(value);
  if (Array.isArray(value)) {
    return value.length === 0 ? "空数组" : `数组 · ${value.length} 项`;
  }

  const entries = Object.entries(value as Record<string, unknown>);
  if (entries.length === 0) return "无参数";
  const parts = entries
    .slice(0, MAX_SUMMARY_KEYS)
    .map(([key, entry]) => `${key}=${parameterValueText(entry)}`);
  if (entries.length > MAX_SUMMARY_KEYS) {
    parts.push(`… 另有 ${entries.length - MAX_SUMMARY_KEYS} 项`);
  }
  return parts.join(" · ");
}

/**
 * 参数完整 JSON：详情抽屉使用两空格缩进，便于人工核对。
 *
 * @param value 后端返回的任意 JSON 参数
 * @returns 格式化 JSON；无参数时返回空字符串
 */
export function auditParametersJson(value: unknown): string {
  if (value === null || value === undefined) return "";
  try {
    return JSON.stringify(value, null, 2) ?? String(value);
  } catch {
    return String(value);
  }
}