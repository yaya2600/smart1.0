// 审计日志 REST 封装：审计列表、会话活动、历史清理与管理员能力探测。
//
// 权限说明：
// - GET /audit 与 GET /session-activity 需要 ReadApiAccess；
// - DELETE /audit/purge 需要 AdminApiAccess；
// - /profile 同样需要 AdminApiAccess，因此可以用它判断当前 API Key 是否具备清理权限。
import { apiGetJson, apiSendJson, withTimeout } from "./apiClient";
import { httpStatusMessage, parseHttpError } from "./apiError";
import type {
  AuditPage,
  AuditPurgeResponse,
  AuditQuery,
  SessionActivityPage,
  SessionActivityQuery,
} from "./auditTypes";

/** 审计日志接口根路径。 */
const AUDIT_PATH = "/api/v1/audit";

/** 会话活动接口路径。 */
const SESSION_ACTIVITY_PATH = "/api/v1/session-activity";

/** 管理员能力探测接口；teamserver 只允许 Admin 角色读取。 */
const PROFILE_PATH = "/api/v1/profile";

/** 列表请求超时，单位毫秒；与 Rust 代理 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 9_000;

/** 清理请求超时，单位毫秒；大表删除可能更慢，单独放宽。 */
const PURGE_TIMEOUT_MS = 15_000;

/** 管理员能力探测超时，单位毫秒。 */
const PROFILE_TIMEOUT_MS = 8_000;

/** 保留天数下限：至少保留最近 1 天。 */
export const MIN_RETENTION_DAYS = 1;

/** 保留天数上限：100 年，避免误输入超大数字导致截止时间计算溢出。 */
export const MAX_RETENTION_DAYS = 36_500;

/**
 * 拉取审计日志。
 *
 * @param query 执行主体/动作/结果筛选与分页参数
 * @returns 分页结果；items 按 id 从新到旧
 */
export async function fetchAudit(query: AuditQuery): Promise<AuditPage> {
  const params = new URLSearchParams();
  const actor = query.actor.trim();
  const action = query.action.trim();
  if (actor) params.set("actor", actor);
  if (action) params.set("action", action);
  if (query.resultStatus) params.set("result_status", query.resultStatus);
  params.set("limit", String(query.limit));
  params.set("offset", String(query.offset));

  const page = await withTimeout(
    apiGetJson<AuditPage>(`${AUDIT_PATH}?${params.toString()}`),
    REQUEST_TIMEOUT_MS,
  );
  if (!page || !Array.isArray(page.items)) {
    throw new Error("审计接口返回格式异常：期望 items 数组");
  }
  return page;
}

/**
 * 拉取操作员会话活动。
 *
 * @param query 操作员/活动筛选与分页参数
 * @returns 分页结果；items 按 id 从新到旧
 */
export async function fetchSessionActivity(
  query: SessionActivityQuery,
): Promise<SessionActivityPage> {
  const params = new URLSearchParams();
  const operator = query.operator.trim();
  const activity = query.activity.trim();
  if (operator) params.set("operator", operator);
  if (activity) params.set("activity", activity);
  params.set("limit", String(query.limit));
  params.set("offset", String(query.offset));

  const page = await withTimeout(
    apiGetJson<SessionActivityPage>(`${SESSION_ACTIVITY_PATH}?${params.toString()}`),
    REQUEST_TIMEOUT_MS,
  );
  if (!page || !Array.isArray(page.items)) {
    throw new Error("会话活动接口返回格式异常：期望 items 数组");
  }
  return page;
}

/**
 * 删除截止时间之前的审计记录。
 *
 * 这是不可撤销的破坏性操作；调用前必须由界面完成二次确认。
 *
 * @param olderThanDays 保留最近多少天；必须是 1–36500 的整数
 * @returns 实际删除条数与截止时间
 */
export async function purgeAudit(olderThanDays: number): Promise<AuditPurgeResponse> {
  if (!Number.isInteger(olderThanDays)) {
    throw new Error("保留天数必须是整数");
  }
  if (olderThanDays < MIN_RETENTION_DAYS || olderThanDays > MAX_RETENTION_DAYS) {
    throw new Error(`保留天数必须在 ${MIN_RETENTION_DAYS}–${MAX_RETENTION_DAYS} 之间`);
  }
  const path = `${AUDIT_PATH}/purge?older_than_days=${olderThanDays}`;
  return withTimeout(
    apiSendJson<AuditPurgeResponse>("DELETE", path),
    PURGE_TIMEOUT_MS,
  );
}

/**
 * 探测当前 API Key 是否具备管理员权限。
 *
 * `/profile` 需要 AdminApiAccess：读取成功即为管理员，401/403 明确表示无权限。
 * 网络错误等无法判定的情况向上抛出，由调用方按“不可用”处理（失败关闭）。
 *
 * @returns true=管理员；false=非管理员
 */
export async function checkAdminAccess(): Promise<boolean> {
  try {
    await withTimeout(apiGetJson<unknown>(PROFILE_PATH), PROFILE_TIMEOUT_MS);
    return true;
  } catch (error) {
    const detail = parseHttpError(error);
    if (detail.status === 401 || detail.status === 403) {
      return false;
    }
    throw error;
  }
}

/**
 * 把保留天数输入解析成整数。
 *
 * @param value 用户输入；允许前后空格
 * @returns 合法天数；空值、非整数或越界返回 null
 */
export function parseRetentionDays(value: string): number | null {
  const trimmed = value.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const days = Number(trimmed);
  if (!Number.isInteger(days) || days < MIN_RETENTION_DAYS || days > MAX_RETENTION_DAYS) {
    return null;
  }
  return days;
}

/** 错误码 → 中文说明；没有匹配时使用服务端原文。 */
const ERROR_LABELS: Record<string, string> = {
  audit_api_error: "teamserver 处理审计请求失败",
  invalid_action: "动作筛选值不合法",
  invalid_target_kind: "对象类型筛选值不合法",
};

/**
 * 把任意审计操作错误转成适合界面展示的一行中文。
 *
 * @param error 任意抛出值
 * @returns 可直接展示的错误文案
 */
export function auditErrorMessage(error: unknown): string {
  const detail = parseHttpError(error);
  const statusText = httpStatusMessage(detail.status);
  if (statusText) return statusText;
  const label = detail.code ? ERROR_LABELS[detail.code] : undefined;
  if (!label) return detail.message || "审计操作失败";
  // 服务端内部错误保留具体原因，便于定位；其余错误只显示结论。
  if (detail.code === "audit_api_error") {
    return `${label}：${detail.message}`;
  }
  return label;
}