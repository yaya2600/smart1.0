// 操作员写操作与错误映射：全部走 teamserver 真实 REST API。
//
// 接口清单：
// - POST   /api/v1/operators                     创建账号
// - PUT    /api/v1/operators/{username}/role     修改角色
// - POST   /api/v1/operators/{username}/logout   强制下线（撤销全部会话）
// - DELETE /api/v1/operators/{username}          删除账号
// - GET    /api/v1/profile                       识别配置文件内置账号
import { apiGetJson, apiSendJson, withTimeout } from "./apiClient";
import type {
  ApiCreatedOperator,
  ApiOperatorLogout,
  ApiOperatorSummary,
  ApiProfile,
  OperatorRole,
} from "./operatorTypes";

/** 操作员接口根路径。 */
const OPERATORS_PATH = "/api/v1/operators";
/** profile 接口路径，用于识别不可修改的内置账号。 */
const PROFILE_PATH = "/api/v1/profile";
/** 写操作超时，单位毫秒；比读请求宽松，覆盖 Argon2 密码摘要计算。 */
const ACTION_TIMEOUT_MS = 12_000;
/** profile 读取超时，单位毫秒；与列表轮询保持一致。 */
const PROFILE_TIMEOUT_MS = 8_000;

/** 创建操作员的表单输入。 */
export interface OperatorCreateInput {
  /** 用户名，提交前会 trim */
  username: string;
  /** 明文密码，只在本次请求体中出现 */
  password: string;
  /** 初始角色 */
  role: OperatorRole;
}

/** 行内写操作类型；用于按行禁用按钮，避免并发写同一账号。 */
export type OperatorActionKind = "role" | "logout" | "delete";

/** 解析后的错误详情。 */
export interface OperatorErrorDetail {
  /** HTTP 状态码；解析失败为 null */
  status: number | null;
  /** teamserver 错误码；解析失败为 null */
  code: string | null;
  /** 服务端原文或网络错误文本 */
  message: string;
}

/** 创建操作员；成功后返回 teamserver 回显的用户名与角色。 */
export async function createOperator(input: OperatorCreateInput): Promise<ApiCreatedOperator> {
  return withTimeout(
    apiSendJson<ApiCreatedOperator>("POST", OPERATORS_PATH, {
      username: input.username.trim(),
      password: input.password,
      role: input.role,
    }),
    ACTION_TIMEOUT_MS,
  );
}

/** 修改操作员角色；成功后返回该操作员的最新摘要。 */
export async function updateOperatorRole(
  username: string,
  role: OperatorRole,
): Promise<ApiOperatorSummary> {
  return withTimeout(
    apiSendJson<ApiOperatorSummary>(
      "PUT",
      `${OPERATORS_PATH}/${encodeURIComponent(username)}/role`,
      { role },
    ),
    ACTION_TIMEOUT_MS,
  );
}

/** 强制操作员下线；返回本次撤销的会话数量。 */
export async function logoutOperator(username: string): Promise<ApiOperatorLogout> {
  return withTimeout(
    apiSendJson<ApiOperatorLogout>(
      "POST",
      `${OPERATORS_PATH}/${encodeURIComponent(username)}/logout`,
    ),
    ACTION_TIMEOUT_MS,
  );
}

/** 删除操作员；teamserver 返回 204 空响应体。 */
export async function deleteOperator(username: string): Promise<void> {
  await withTimeout(
    apiSendJson<null>("DELETE", `${OPERATORS_PATH}/${encodeURIComponent(username)}`),
    ACTION_TIMEOUT_MS,
  );
}

/**
 * 读取配置文件内置的操作员名单。
 *
 * 这些账号来自 profile，teamserver 不允许在运行时改角色或删除；
 * 前端提前禁用对应按钮，避免用户点了才看到 404。
 */
export async function fetchProfileOperatorNames(): Promise<Set<string>> {
  const profile = await withTimeout(
    apiGetJson<ApiProfile>(PROFILE_PATH),
    PROFILE_TIMEOUT_MS,
  );
  const operators = Array.isArray(profile?.operators) ? profile.operators : [];
  return new Set(operators.map((operator) => operator.name));
}

/**
 * 解析 Rust 代理层返回的错误文本。
 *
 * Rust 侧格式固定为：`{url} returned HTTP {status}: {body}`，
 * body 通常是 teamserver 的 `{"error":{"code":"...","message":"..."}}`。
 * 解析失败时保留原文，避免吞掉证书或网络错误。
 */
export function parseOperatorError(error: unknown): OperatorErrorDetail {
  const raw = error instanceof Error ? error.message : String(error);
  const match = /returned HTTP (\d+): ([\s\S]*)$/.exec(raw);
  const status = match ? Number(match[1]) : null;
  const bodyText = match ? match[2] : raw;

  try {
    const parsed = JSON.parse(bodyText) as {
      error?: { code?: unknown; message?: unknown };
    };
    const code = typeof parsed.error?.code === "string" ? parsed.error.code : null;
    const message =
      typeof parsed.error?.message === "string" ? parsed.error.message : bodyText;
    return { status, code, message };
  } catch {
    return { status, code: null, message: raw };
  }
}

/** 错误码 → 中文说明；没有匹配时使用服务端原文。 */
const ERROR_LABELS: Record<string, string> = {
  operator_exists: "操作员用户名已存在",
  invalid_operator: "用户名或密码不能为空",
  operator_not_found: "操作员不存在，或该账号来自配置文件、无法在线修改",
  operator_audit_unavailable: "审计日志不可用，操作未完成",
  operator_api_error: "teamserver 处理操作员请求失败",
  unauthorized: "没有权限管理操作员，请检查 API Key",
  forbidden: "当前 API Key 角色无权管理操作员",
};

/** 把任意写操作错误转成适合 Toast 展示的一行中文。 */
export function operatorErrorMessage(error: unknown): string {
  const detail = parseOperatorError(error);
  if (detail.status === 401 || detail.status === 403) {
    return ERROR_LABELS.unauthorized;
  }
  if (detail.status === 429) {
    return "请求过于频繁，请稍后重试";
  }
  const label = detail.code ? ERROR_LABELS[detail.code] : undefined;
  if (!label) {
    return detail.message || "操作失败";
  }
  // 审计/服务端内部错误保留具体原因，便于定位；其余错误只显示结论。
  if (detail.code === "operator_audit_unavailable" || detail.code === "operator_api_error") {
    return `${label}：${detail.message}`;
  }
  return label;
}
