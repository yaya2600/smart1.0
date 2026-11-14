// 凭证仓库命令封装：列表、详情、外部导入。
//
// v2 是单进程单用户：没有 REST、没有 operator 鉴权，所有数据经 Tauri invoke
// 直调 Rust 侧 `Arc<Core>`。本模块只负责参数组装、超时与错误文案，
// 不持有 React 状态，也不在这里做字段合法性判定（Rust 侧是唯一权威）。
import { credentialCreate, credentialList, credentialShow, withTimeout } from "./commands.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";
import type {
  ApiCreatedCredential,
  ApiCredentialPage,
  ApiCredentialSummary,
  CredentialImportInput,
  CredentialQuery,
} from "./credentialTypes.ts";

/** 列表与详情请求超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 9_000;

/** 导入请求超时，单位毫秒。导入会先确保合成 agent 存在，留更长余量。 */
const IMPORT_TIMEOUT_MS = 12_000;

/** 端口合法范围：u16。 */
const MIN_PORT = 0;
/** 端口合法范围：u16 最大值。 */
const MAX_PORT = 65_535;

/**
 * 凭证命令入口集合。
 *
 * 默认实现直调 `commands.ts` 的 Tauri 包装；测试注入假实现，
 * 这样参数组装可以在没有 Tauri 运行时的 node 环境里断言。
 */
export interface CredentialGateway {
  /** 分页列表；参数键一律 camelCase。 */
  list(params: Record<string, unknown>): Promise<unknown>;
  /** 单条详情；id 为数据库主键。 */
  show(id: number): Promise<unknown>;
  /** 写入一条回灌凭据。 */
  create(params: Record<string, unknown>): Promise<unknown>;
}

/** 默认网关：Tauri 直调。 */
const defaultGateway: CredentialGateway = {
  list: (params) => credentialList(params),
  show: (id) => credentialShow(id),
  create: (params) => credentialCreate(params),
};

/**
 * 拉取凭证列表。
 *
 * @param query 名称/操作员筛选与分页参数
 * @param gateway 命令入口，测试可注入假实现
 * @returns 分页结果；items 按 id 从新到旧
 */
export async function fetchCredentials(
  query: CredentialQuery,
  gateway: CredentialGateway = defaultGateway,
): Promise<ApiCredentialPage> {
  // 空白过滤串不落键：Rust 命令层虽会把空串当「不过滤」，
  // 但少传一个键能让链路上少一次无意义的归一。
  const params: Record<string, unknown> = { limit: query.limit, offset: query.offset };
  const name = query.name.trim();
  const operator = query.operator.trim();
  if (name) params.name = name;
  if (operator) params.operator = operator;

  const page = (await withTimeout(
    gateway.list(params),
    REQUEST_TIMEOUT_MS,
  )) as ApiCredentialPage;
  if (!page || !Array.isArray(page.items)) {
    throw new Error("凭证接口返回格式异常：期望 items 数组");
  }
  return page;
}

/**
 * 拉取单条凭证详情。
 *
 * @param id 数据库主键
 * @param gateway 命令入口，测试可注入假实现
 * @returns 最新凭证记录
 */
export async function fetchCredential(
  id: number,
  gateway: CredentialGateway = defaultGateway,
): Promise<ApiCredentialSummary> {
  return (await withTimeout(
    gateway.show(id),
    REQUEST_TIMEOUT_MS,
  )) as ApiCredentialSummary;
}

/**
 * 导入一条外部凭证。
 *
 * 只提交表单中真正填写的可选字段；空字符串不写入，
 * 让后端保持 metadata 干净。`secretKind` 是 Tauri 形参名，
 * 命令层会自动归一成 dispatch 认识的 `secret_kind`。
 *
 * @param input 表单值
 * @param gateway 命令入口，测试可注入假实现
 * @returns 新建记录的主键与回显字段
 */
export async function importCredential(
  input: CredentialImportInput,
  gateway: CredentialGateway = defaultGateway,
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
  if (secretKind) body.secretKind = secretKind;
  if (port !== null) body.port = port;

  return (await withTimeout(
    gateway.create(body),
    IMPORT_TIMEOUT_MS,
  )) as ApiCreatedCredential;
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
  INVALID_ARGS: "凭证参数无效",
  NOT_FOUND: "凭证不存在，可能已被清理",
  DB_ERROR: "数据库操作失败",
};

/** 需要附带服务端原文的错误码：具体原因对排查有价值。 */
const DETAILED_CODES = new Set(["INVALID_ARGS", "DB_ERROR"]);

/** 把任意凭证操作错误转成适合 Toast 展示的一行中文。 */
export function credentialErrorMessage(error: unknown): string {
  const detail = parseHttpError(error);
  const statusText = httpStatusMessage(detail.status);
  if (statusText) return statusText;
  const label = detail.code ? ERROR_LABELS[detail.code] : undefined;
  if (!label) return detail.message || "凭证操作失败";
  // 参数/落库错误保留具体原因，便于定位；其余错误只显示结论。
  if (detail.code !== null && DETAILED_CODES.has(detail.code)) {
    return `${label}：${detail.message}`;
  }
  return label;
}

