// 载荷写操作：列表、提交构建、轮询任务、下载产物。
//
// 与 listenerActions 同一分层：只负责把界面输入翻译成 REST 请求，
// 并把 Rust 代理层抛出的 HTTP 错误翻译成可读中文，不持有 React 状态。
import { apiDownload, apiGet, apiGetJson, apiSendJson, withTimeout } from "./apiClient.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";
import type {
  ApiPayloadCapabilities,
  ApiPayloadJobStatus,
  ApiPayloadSummary,
  PayloadBuildInput,
  PayloadImportInput,
  PayloadImportResult,
} from "./payloadTypes.ts";

/** 载荷集合接口路径。 */
const PAYLOADS_PATH = "/api/v1/payloads";

/** 列表 / 任务轮询超时，单位毫秒。 */
const QUERY_TIMEOUT_MS = 8_000;

/** 提交构建超时，单位毫秒；略大于 Rust 侧 10 秒，让 Rust 的错误先返回。 */
const ACTION_TIMEOUT_MS = 12_000;

/** 下载超时，单位毫秒。产物可能有几十 MB，给足时间。 */
const DOWNLOAD_TIMEOUT_MS = 60_000;

/**
 * 前端允许导入的最大产物字节数（32 MiB）。
 *
 * 服务端上限是 64 MiB，但请求要经 Tauri 代理且 base64 会膨胀约 1.34 倍，
 * 代理侧总超时只有 10 秒；32 MiB 给常见 Phantom 产物留足余量，
 * 也避免用户在网络上传到一半才失败。
 */
export const IMPORT_MAX_BYTES = 32 * 1024 * 1024;

/** 拉取已构建载荷列表；响应必须是数组。 */
export async function listPayloads(): Promise<ApiPayloadSummary[]> {
  const data = await withTimeout(
    apiGetJson<ApiPayloadSummary[]>(PAYLOADS_PATH),
    QUERY_TIMEOUT_MS,
  );
  if (!Array.isArray(data)) {
    throw new Error("载荷接口返回格式异常：期望数组");
  }
  return data;
}

/**
 * 组装构建请求体。
 *
 * 可选字段为空时不发送，交给 teamserver 用 profile 默认值；
 * 显式发送 `undefined` 会被 JSON.stringify 丢掉，但保留分支更易读。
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
 * teamserver 返回 202 + `{ job_id }`，真正编译在后台任务里进行，
 * 因此这里只拿到任务 ID，进度由 `getPayloadJob` 轮询。
 */
export async function submitPayloadBuild(input: PayloadBuildInput): Promise<string> {
  const response = await withTimeout(
    apiSendJson<{ job_id?: unknown }>("POST", `${PAYLOADS_PATH}/build`, buildPayloadBody(input)),
    ACTION_TIMEOUT_MS,
  );
  if (!response || typeof response.job_id !== "string" || response.job_id.length === 0) {
    throw new Error("构建接口未返回 job_id");
  }
  return response.job_id;
}

/** 查询单个构建任务状态。 */
export async function getPayloadJob(jobId: string): Promise<ApiPayloadJobStatus> {
  return withTimeout(
    apiGetJson<ApiPayloadJobStatus>(`${PAYLOADS_PATH}/jobs/${encodeURIComponent(jobId)}`),
    QUERY_TIMEOUT_MS,
  );
}

/** 查询当前 teamserver 主机支持的构建能力。 */
export async function getPayloadCapabilities(): Promise<ApiPayloadCapabilities> {
  const data = await withTimeout(
    apiGetJson<ApiPayloadCapabilities>(`${PAYLOADS_PATH}/capabilities`),
    QUERY_TIMEOUT_MS,
  );
  if (typeof data?.phantom_buildable !== "boolean") {
    throw new Error("构建能力接口返回格式异常：缺少 phantom_buildable");
  }
  return data;
}

/**
 * 导入在外部构建机（例如 10.10.10.7）编译好的 Phantom ELF。
 *
 * 只登记元数据与产物，不在本机编译；监听器名用于归属和权限校验。
 */
export async function importPayload(input: PayloadImportInput): Promise<PayloadImportResult> {
  const response = await withTimeout(
    apiSendJson<PayloadImportResult>("POST", `${PAYLOADS_PATH}/import`, {
      listener: input.listener,
      name: input.name,
      artifact_base64: input.artifact_base64,
    }),
    ACTION_TIMEOUT_MS,
  );
  if (!response || typeof response.payload_id !== "string" || response.payload_id.length === 0) {
    throw new Error("导入接口未返回 payload_id");
  }
  return response;
}

/**
 * 导出 Phantom 的 Linux 构建脚本（纯文本）。
 *
 * 方案 B：正式 teamserver 仍在本机，Linux 机器只负责编译。脚本由服务端按
 * 监听器配置生成，内含回连地址、ECDH 公钥与初始化密钥，因此只应落到本机
 * 下载目录，拷到构建机后 chmod 600 并在构建完成后删除。
 */
export async function getPhantomBuildScript(listener: string): Promise<string> {
  return withTimeout(
    apiGet(`${PAYLOADS_PATH}/build-script?listener=${encodeURIComponent(listener)}`),
    QUERY_TIMEOUT_MS,
  );
}

/** 删除 teamserver 上的一条载荷构建记录及其产物；成功返回空响应。 */
export async function deletePayload(id: string): Promise<void> {
  await withTimeout(
    apiSendJson<null>("DELETE", `${PAYLOADS_PATH}/${encodeURIComponent(id)}`),
    ACTION_TIMEOUT_MS,
  );
}

/** 下载产物到系统下载目录，返回落盘绝对路径。 */
export async function downloadPayload(payload: { id: string; name: string }): Promise<string> {
  return withTimeout(
    apiDownload(
      `${PAYLOADS_PATH}/${encodeURIComponent(payload.id)}/download`,
      payload.name,
    ),
    DOWNLOAD_TIMEOUT_MS,
  );
}

/** 错误码 → 中文说明；没有匹配时使用服务端原文。 */
const ERROR_LABELS: Record<string, string> = {
  listener_not_found: "监听器不存在，可能已被删除",
  invalid_format: "输出格式无效",
  invalid_agent_type: "Agent 类型无效",
  unsupported_agent_format: "该 Agent 不支持所选输出格式",
  invalid_arch: "目标架构无效",
  invalid_amsi_etw: "AMSI/ETW 模式无效",
  payload_not_found: "载荷不存在，可能已被清理",
  payload_not_ready: "载荷尚未构建完成",
  payload_stale: "监听器配置已变更，旧载荷已失效，请重新构建",
  job_not_found: "构建任务不存在",
  payload_list_failed: "读取载荷列表失败",
  payload_build_create_failed: "创建构建任务失败",
  payload_download_failed: "下载载荷失败",
  payload_delete_failed: "删除载荷失败",
  invalid_artifact_encoding: "产物内容不是合法的 base64",
  empty_artifact: "产物文件为空",
  artifact_too_large: "产物超过导入大小上限",
  invalid_artifact_format: "产物不是 ELF 文件，Phantom 只能导入 Linux ELF",
  invalid_artifact_arch: "产物不是 x86-64 ELF，Phantom 只支持 x64",
  invalid_payload_name: "文件名必须以 phantom 开头",
  payload_import_failed: "导入载荷失败",
  payload_import_listener_lookup_failed: "读取监听器失败，无法确认产物归属",
  unsupported_listener: "该监听器不支持 Phantom 构建",
  build_script_failed: "生成构建脚本失败",
  build_script_listener_lookup_failed: "读取监听器失败，无法生成构建脚本",
  ecdh_keypair_load_failed: "读取监听器 ECDH 密钥失败",
};

/** 需要附带服务端原文的错误码：具体原因对排查有价值。 */
const DETAILED_CODES = new Set([
  "invalid_format",
  "invalid_agent_type",
  "unsupported_agent_format",
  "invalid_arch",
  "invalid_amsi_etw",
  "payload_stale",
  "invalid_artifact_encoding",
  "artifact_too_large",
  "invalid_artifact_format",
  "invalid_artifact_arch",
  "invalid_payload_name",
]);

/** 把任意写操作错误转成适合 Toast 展示的一行中文。 */
export function payloadErrorMessage(error: unknown): string {
  const detail = parseHttpError(error);
  // 401/403/429 统一走 apiError 里的通用文案，避免每个页面各写一份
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