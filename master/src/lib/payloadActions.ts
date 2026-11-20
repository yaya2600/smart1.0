// 载荷写操作：列表、提交构建、轮询任务、能力探测、删除与下载。
//
// v2 是单进程单用户：没有 REST、没有 HTTP，所有调用都经 `commands.ts` 的
// Tauri 包装直调 Rust 侧 `Arc<Core>`。本模块只负责参数组装、超时与错误文案，
// 不持有 React 状态，也不在这里做业务判定（core 侧是唯一权威）。
//
// 参数命名：Tauri 前端形参一律 camelCase（例如 `amsiEtw`），Rust 命令层负责折回 dispatch 认识的 snake_case。
import {
  payloadBuild,
  payloadCapabilities,
  payloadDelete,
  payloadDownload,
  payloadJob,
  payloadList,
  withTimeout,
} from "./commands.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";
import type {
  ApiPayloadCapabilities,
  ApiPayloadJobStatus,
  ApiPayloadSummary,
  PayloadBuildInput,
} from "./payloadTypes.ts";

/** 列表 / 任务轮询 / 能力探测超时，单位毫秒。 */
const QUERY_TIMEOUT_MS = 8_000;

/** 构建、删除超时，单位毫秒；略大于 Rust 侧 10 秒，让 Rust 的错误先返回。 */
const ACTION_TIMEOUT_MS = 12_000;

/** 下载超时，单位毫秒。产物可能有几十 MB，且包含 base64 解码与落盘。 */
const DOWNLOAD_TIMEOUT_MS = 60_000;

/**
 * 载荷命令入口集合。
 *
 * 默认实现直调 `commands.ts` 的 Tauri 包装；测试注入假实现，
 * 这样参数组装可以在没有 Tauri 运行时的 node 环境里断言。
 */
export interface PayloadGateway {
  /** 已构建载荷列表；返回裸数组。 */
  list(): Promise<unknown>;
  /** 提交构建任务；返回 `{ job_id }`。 */
  build(params: Record<string, unknown>): Promise<unknown>;
  /** 查询单个构建任务状态。 */
  job(jobId: string): Promise<unknown>;
  /** 探测本机构建能力；返回 `{ phantom_buildable, platform }`。 */
  capabilities(): Promise<unknown>;
  /** 删除一条构建记录与产物。 */
  remove(id: string): Promise<unknown>;
  /** 下载产物到系统下载目录；返回落盘绝对路径。 */
  download(id: string, name?: string): Promise<string>;
}

/** 默认网关：Tauri 直调。 */
const defaultGateway: PayloadGateway = {
  list: () => payloadList(),
  build: (params) => payloadBuild(params),
  job: (jobId) => payloadJob(jobId),
  capabilities: () => payloadCapabilities(),
  remove: (id) => payloadDelete(id),
  download: (id, name) => payloadDownload(id, name),
};

/**
 * 拉取已构建载荷列表。
 *
 * @param gateway 命令入口，测试可注入假实现
 * @returns 载荷摘要数组；空数组表示本机还没有成功构建
 */
export async function listPayloads(gateway: PayloadGateway = defaultGateway): Promise<ApiPayloadSummary[]> {
  const data = await withTimeout(gateway.list(), QUERY_TIMEOUT_MS);
  if (!Array.isArray(data)) {
    throw new Error("载荷接口返回格式异常：期望数组");
  }
  return data as ApiPayloadSummary[];
}

/**
 * 组装构建请求体（dispatch 层形态）。
 *
 * 可选字段为空时不发送，交给 core 用 profile 默认值；
 * 这里刻意保留 snake_case 的 `amsi_etw`，`payloadFormat.test.ts` 已锁定该输出。
 */
export function buildPayloadBody(input: PayloadBuildInput): Record<string, unknown> {
  const body: Record<string, unknown> = {
    listener: input.listener,
    arch: input.arch,
    format: input.format,
    agent: input.agent,
  };
  if (input.sleep !== undefined) body.sleep = input.sleep;
  if (input.amsi_etw !== undefined) body.amsi_etw = input.amsi_etw;
  return body;
}

/**
 * 提交构建任务。
 *
 * core 返回 `{ job_id }`，真正编译在后台任务里进行，进度由 `getPayloadJob` 轮询。
 *
 * @param input 表单值
 * @param gateway 命令入口，测试可注入假实现
 * @returns 构建任务号
 */
export async function submitPayloadBuild(
  input: PayloadBuildInput,
  gateway: PayloadGateway = defaultGateway,
): Promise<string> {
  const body = buildPayloadBody(input);
  // dispatch 只认 snake_case 的 `amsi_etw`；Tauri 形参必须是 camelCase。
  if (body.amsi_etw !== undefined) {
    body.amsiEtw = body.amsi_etw;
    delete body.amsi_etw;
  }
  const response = (await withTimeout(gateway.build(body), ACTION_TIMEOUT_MS)) as { job_id?: unknown } | null;
  if (!response || typeof response.job_id !== "string" || response.job_id.length === 0) {
    throw new Error("构建接口未返回 job_id");
  }
  return response.job_id;
}

/**
 * 查询单个构建任务状态。
 *
 * @param jobId 提交构建时拿到的任务号
 * @param gateway 命令入口，测试可注入假实现
 * @returns `{ job_id, status, agent_type, payload_id, size_bytes, error }`
 */
export async function getPayloadJob(
  jobId: string,
  gateway: PayloadGateway = defaultGateway,
): Promise<ApiPayloadJobStatus> {
  return (await withTimeout(gateway.job(jobId), QUERY_TIMEOUT_MS)) as ApiPayloadJobStatus;
}

/**
 * 查询当前主机支持的构建能力。
 *
 * @param gateway 命令入口，测试可注入假实现
 * @returns `{ phantom_buildable, platform }`
 */
export async function getPayloadCapabilities(
  gateway: PayloadGateway = defaultGateway,
): Promise<ApiPayloadCapabilities> {
  const data = (await withTimeout(gateway.capabilities(), QUERY_TIMEOUT_MS)) as ApiPayloadCapabilities | null;
  if (typeof data?.phantom_buildable !== "boolean") {
    throw new Error("构建能力接口返回格式异常：缺少 phantom_buildable");
  }
  return data;
}

/**
 * 删除一条载荷构建记录及其产物。
 *
 * @param id 载荷 ID
 * @param gateway 命令入口，测试可注入假实现
 */
export async function deletePayload(id: string, gateway: PayloadGateway = defaultGateway): Promise<void> {
  await withTimeout(gateway.remove(id), ACTION_TIMEOUT_MS);
}

/**
 * 下载产物到系统下载目录。
 *
 * 落盘在 Rust 命令层完成（解 base64 信封 → 写文件），前端只拿绝对路径。
 *
 * @param payload 载荷记录；只用 id 与 name
 * @param gateway 命令入口，测试可注入假实现
 * @returns 落盘后的绝对路径
 */
export async function downloadPayload(
  payload: { id: string; name: string },
  gateway: PayloadGateway = defaultGateway,
): Promise<string> {
  return withTimeout(gateway.download(payload.id, payload.name), DOWNLOAD_TIMEOUT_MS);
}

/** 错误码 → 中文说明；没有匹配时使用服务端原文。 */
const ERROR_LABELS: Record<string, string> = {
  INVALID_ARGS: "载荷参数无效",
  NOT_FOUND: "载荷或构建任务不存在，可能已被清理",
  PAYLOAD_LIST_FAILED: "读取载荷列表失败",
  PAYLOAD_JOB_FETCH_FAILED: "读取构建任务状态失败",
  PAYLOAD_BUILD_LISTENER_LOOKUP_FAILED: "读取监听器失败，无法提交构建",
  PAYLOAD_BUILD_CREATE_FAILED: "创建构建任务失败",
  ECDH_KEYPAIR_LOAD_FAILED: "读取监听器 ECDH 密钥失败",
  PAYLOAD_DOWNLOAD_FAILED: "下载载荷失败",
  PAYLOAD_STALE: "监听器配置已变更，旧载荷已失效，请重新构建",
  PAYLOAD_DELETE_FAILED: "删除载荷失败",
  UNSUPPORTED_LISTENER: "该监听器不支持 Phantom 构建",
};

/** 需要附带服务端原文的错误码：具体原因对排查有价值。 */
const DETAILED_CODES = new Set(["INVALID_ARGS"]);

/** 把任意载荷操作错误转成适合 Toast 展示的一行中文。 */
export function payloadErrorMessage(error: unknown): string {
  const detail = parseHttpError(error);
  // 历史错误文本里可能仍带 HTTP 状态；v2 直调恒为 null，这里只做兼容。
  const statusLabel = httpStatusMessage(detail.status);
  if (statusLabel !== null) return statusLabel;
  const label = detail.code ? ERROR_LABELS[detail.code] : undefined;
  if (!label) {
    return detail.message || "操作失败";
  }
  if (detail.code !== null && DETAILED_CODES.has(detail.code)) {
    return `${label}：${detail.message}`;
  }
  return label;
}
