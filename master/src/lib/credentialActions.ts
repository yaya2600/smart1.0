// 凭证仓库 REST 封装：列表、详情、外部导入。
//
// 权限说明：
// - GET 需要 ReadApiAccess；
// - POST 需要 TaskAgentApiAccess；
// - teamserver 没有 DELETE 接口，界面不提供删除按钮。
import { apiGetJson, apiSendJson, withTimeout } from "./apiClient";
import { httpStatusMessage, parseHttpError } from "./apiError";
import type {
  ApiCreatedCredential,
  ApiCredentialPage,
  ApiCredentialSummary,
  CredentialImportInput,
  CredentialQuery,
} from "./credentialTypes";

/** 凭证接口根路径。 */
const CREDENTIALS_PATH = "/api/v1/credentials";

/** 列表与详情请求超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 9_000;

/** 导入请求超时，单位毫秒。导入会先确保合成 agent 存在，留更长余量。 */
const IMPORT_TIMEOUT_MS = 12_000;

/** 端口合法范围：u16。 */
const MIN_PORT = 0;
/** 端口合法范围：u16 最大值。 */
const MAX_PORT = 65_535;

/**
 * 拉取凭证列表。
 *
 * @param query 名称/操作员筛选与分页参数
 * @returns 分页结果；items 按 id 从新到旧
 */
export async function fetchCredentials(query: CredentialQuery): Promise<ApiCredentialPage> {
  const params = new URLSearchParams();
  if (query.name.trim()) params.set("name", query.name.trim());
  if (query.operator.trim()) params.set("operator", query.operator.trim());
  params.set("limit", String(query.limit));
  params.set("offset", String(query.offset));

  const page = await withTimeout(
    apiGetJson<ApiCredentialPage>(`${CREDENTIALS_PATH}?${params.toString()}`),
    REQUEST_TIMEOUT_MS,
  );
  if (!page || !Array.isArray(page.items)) {
    throw new Error("凭证接口返回格式异常：期望 items 数组");
  }
  return page;
}

/**
 * 拉取单条凭证详情。
 *
 * @param id 数据库主键
 * @returns 最新凭证记录
 */
export async function fetchCredential(id: number): Promise<ApiCredentialSummary> {
  return withTimeout(
    apiGetJson<ApiCredentialSummary>(`${CREDENTIALS_PATH}/${id}`),
    REQUEST_TIMEOUT_MS,
  );
}

/**
 * 导入一条外部凭证。
 *
 * 只提交表单中真正填写的可选字段；空字符串不写入，
 * 让后端保持 metadata 干净。
 *
 * @param input 表单值
 * @returns 新建记录的主键与回显字段
 */
export async function importCredential(
  input: CredentialImportInput,
): Promise<ApiCreatedCredential> {
  const port = parsePort(input.port);
  const body: Record<string, unknown> = {
    name: input.name.trim(),
    content: input.content,
  };
  const host = input.host.trim();
  const protocol = input.protocol.trim();
  const domain = input.domain.trim();
  const secretKind = input.secretKind.trim();
  if (host) body.host = host;
  if (protocol) body.protocol = protocol;
  if (domain) body.domain = domain;
  if (secretKind) body.secret_kind = secretKind;
  if (port !== null) body.port = port;

  return withTimeout(
    apiSendJson<ApiCreatedCredential>("POST", CREDENTIALS_PATH, body),
    IMPORT_TIMEOUT_MS,
  );
}

/**
 * 把端口输入转成数字。
 *
 * @param value 用户输入；空字符串表示不填写
 * @returns 0–65535 的整数；空值返回 null
 * @throws 端口不是整数或越界时抛错，供表单校验使用
 */
export function parsePort(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) {
    throw new Error("端口必须是 0–65535 的整数");
  }
  const port = Number(trimmed);
  if (!Number.isInteger(port) || port < MIN_PORT || port > MAX_PORT) {
    throw new Error("端口必须是 0–65535 的整数");
  }
  return port;
}

/** 错误码 → 中文说明；没有匹配时使用服务端原文。 */
const ERROR_LABELS: Record<string, string> = {
  invalid_credential_id: "凭证编号无效",
  credential_not_found: "凭证不存在，可能已被清理",
  invalid_credential_ingest: "凭证内容不完整：名称和明文都必须填写",
  credential_api_error: "teamserver 处理凭证请求失败",
};

/** 把任意凭证操作错误转成适合 Toast 展示的一行中文。 */
export function credentialErrorMessage(error: unknown): string {
  const detail = parseHttpError(error);
  const statusText = httpStatusMessage(detail.status);
  if (statusText) return statusText;
  const label = detail.code ? ERROR_LABELS[detail.code] : undefined;
  if (!label) return detail.message || "凭证操作失败";
  // 服务端内部错误保留具体原因，便于定位；其余错误只显示结论。
  if (detail.code === "credential_api_error") {
    return `${label}：${detail.message}`;
  }
  return label;
}