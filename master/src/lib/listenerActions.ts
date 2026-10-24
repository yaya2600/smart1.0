// 监听器写操作：创建、编辑、启动、停止、删除、TLS 证书热加载。
//
// 这里只负责「把界面输入翻译成 teamserver 的 REST 请求」以及「把 Rust 代理层
// 抛出的 HTTP 错误翻译成可读中文」，不持有 React 状态，便于在页面和测试中复用。
import { apiSendJson, withTimeout } from "./apiClient";
import type { ApiListenerSummary } from "./listenerTypes";

/** 行内写操作种类：启动、停止、编辑、删除、证书热加载；用于按钮防连点与文案切换。 */
export type ListenerActionKind = "start" | "stop" | "edit" | "delete" | "tls";

/** 新建监听器时可选的协议档位；HTTP 与 HTTPS 最终都映射到 teamserver 的 http。 */
export type ListenerProtocolChoice = "https" | "http" | "dns" | "smb" | "external";

/** 新建监听器表单提交的原始输入；端口保留字符串，交给校验与 payload 构造处理。 */
export interface ListenerCreateInput {
  /** 监听器唯一名称 */
  name: string;
  /** 界面协议档位 */
  protocol: ListenerProtocolChoice;
  /** HTTP/DNS 本地绑定地址 */
  hostBind: string;
  /** HTTP/DNS 本地绑定端口（字符串形式） */
  portBind: string;
  /** HTTP 回连主机，多个用逗号分隔 */
  callbackHost: string;
  /** SMB 命名管道名 */
  pipeName: string;
  /** DNS C2 域名后缀 */
  domain: string;
  /** External 在主 HTTP 端口注册的路径 */
  endpoint: string;
}

/** 写请求超时，单位毫秒。略大于 Rust 侧 10 秒，让 Rust 的错误先返回。 */
const ACTION_TIMEOUT_MS = 12_000;

/** 监听器集合接口路径。 */
const LISTENERS_PATH = "/api/v1/listeners";

/** 回连主机缺省值：本机回环，适合当前单机验证环境。 */
const DEFAULT_CALLBACK_HOST = "127.0.0.1";

/** 主机轮询策略缺省值：与 teamserver 现有 default 监听器保持一致。 */
const DEFAULT_HOST_ROTATION = "round-robin";

/** DNS 记录类型缺省值：当前 DNS C2 主路径使用 TXT。 */
const DEFAULT_DNS_RECORD_TYPES = ["TXT"];

/** 错误响应中常见的稳定错误码。 */
export interface ListenerErrorDetail {
  /** HTTP 状态码；无法解析时为 null */
  status: number | null;
  /** teamserver 返回的机器可读错误码；无法解析时为 null */
  code: string | null;
  /** teamserver 返回的英文说明；无法解析时为原始错误文本 */
  message: string;
}

/** 把逗号/换行分隔的回连主机拆成数组；为空时回落到本机地址。 */
function parseCallbackHosts(value: string): string[] {
  const hosts = value
    .split(/[,\n]/)
    .map((item) => item.trim())
    .filter(Boolean);
  return hosts.length > 0 ? hosts : [DEFAULT_CALLBACK_HOST];
}

/** 把表单输入组装成 teamserver 的 ListenerConfig 外层结构。 */
export function buildListenerPayload(input: ListenerCreateInput): Record<string, unknown> {
  const name = input.name.trim();
  const protocol = input.protocol;

  if (protocol === "smb") {
    return {
      protocol: "smb",
      config: {
        name,
        pipe_name: input.pipeName.trim(),
      },
    };
  }

  if (protocol === "dns") {
    return {
      protocol: "dns",
      config: {
        name,
        host_bind: input.hostBind.trim(),
        port_bind: Number(input.portBind),
        domain: input.domain.trim(),
        record_types: DEFAULT_DNS_RECORD_TYPES,
      },
    };
  }

  if (protocol === "external") {
    return {
      protocol: "external",
      config: {
        name,
        endpoint: input.endpoint.trim(),
      },
    };
  }

  // HTTP 与 HTTPS 共用 teamserver 的 http 协议，secure 决定是否启用 TLS。
  return {
    protocol: "http",
    config: {
      name,
      hosts: parseCallbackHosts(input.callbackHost),
      host_bind: input.hostBind.trim(),
      host_rotation: DEFAULT_HOST_ROTATION,
      port_bind: Number(input.portBind),
      port_conn: Number(input.portBind),
      behind_redirector: false,
      headers: [],
      uris: [],
      secure: protocol === "https",
      legacy_mode: true,
      suppress_opsec_warnings: false,
    },
  };
}

/**
 * 构造编辑监听器的 PUT 请求体。
 *
 * 关键点：必须从当前配置深拷贝后再改字段。
 * teamserver 的 PUT 接收完整 ListenerConfig，而我们表单只覆盖少数几个字段；
 * 如果按创建逻辑重新拼一个对象，headers / uris / behind_redirector /
 * suppress_opsec_warnings / record_types 等未展示字段会被静默清空。
 *
 * @param current 列表接口返回的当前监听器摘要
 * @param input 表单输入（协议在编辑模式下锁定，以 current.protocol 为准）
 * @returns 可直接 PUT 的完整配置对象
 */
export function buildListenerUpdatePayload(
  current: ApiListenerSummary,
  input: ListenerCreateInput,
): Record<string, unknown> {
  // structuredClone 能保留数组与嵌套对象；该 API 在 Tauri 使用的 WebView2 中可用
  const envelope = structuredClone(
    current.config ?? { protocol: current.protocol, config: { name: current.name } },
  ) as Record<string, unknown>;
  const config = (
    typeof envelope.config === "object" && envelope.config !== null
      ? envelope.config
      : { name: current.name }
  ) as Record<string, unknown>;
  envelope.protocol = current.config?.protocol ?? current.protocol;
  envelope.config = config;
  config.name = input.name.trim();

  const protocol = current.protocol;

  if (protocol === "smb") {
    config.pipe_name = input.pipeName.trim();
    return envelope;
  }

  if (protocol === "dns") {
    config.host_bind = input.hostBind.trim();
    config.port_bind = Number(input.portBind);
    config.domain = input.domain.trim();
    // record_types 保持不变：编辑表单没有暴露该字段
    return envelope;
  }

  if (protocol === "external") {
    config.endpoint = input.endpoint.trim();
    return envelope;
  }

  // HTTP / HTTPS
  config.host_bind = input.hostBind.trim();
  const oldBind = Number(config.port_bind);
  const oldConn = typeof config.port_conn === "number" ? config.port_conn : oldBind;
  const newBind = Number(input.portBind);
  config.port_bind = newBind;
  // 只有原本 port_conn 与 port_bind 相同（直连部署）时才跟随新端口；
  // 若两者不同，说明配置了重定向器，保留原回连端口不动。
  if (oldConn === oldBind) {
    config.port_conn = newBind;
  }
  // 回连主机留空表示「保持现有值」：避免把服务端的空 hosts（走 profile 默认）
  // 误改成 127.0.0.1。
  const callback = input.callbackHost.trim();
  if (callback) {
    config.hosts = parseCallbackHosts(callback);
  }
  return envelope;
}

/** 创建监听器；成功返回 teamserver 生成的摘要。 */
export async function createListener(input: ListenerCreateInput): Promise<ApiListenerSummary> {
  return withTimeout(
    apiSendJson<ApiListenerSummary>("POST", LISTENERS_PATH, buildListenerPayload(input)),
    ACTION_TIMEOUT_MS,
  );
}

/**
 * 编辑监听器；成功返回 teamserver 的权威摘要。
 *
 * 运行中的监听器会先停止、写入新配置、再按新配置重启；
 * 重启失败时配置已落库但状态停在 Stopped，调用方需要 refresh 以服务端为准。
 */
export async function updateListener(
  name: string,
  payload: Record<string, unknown>,
): Promise<ApiListenerSummary> {
  return withTimeout(
    apiSendJson<ApiListenerSummary>(
      "PUT",
      `${LISTENERS_PATH}/${encodeURIComponent(name)}`,
      payload,
    ),
    ACTION_TIMEOUT_MS,
  );
}

/**
 * 热加载 HTTPS 监听器证书。
 *
 * 服务端只替换后续握手的证书，已建立的连接不受影响；成功返回 204 空响应体。
 */
export async function reloadListenerTls(
  name: string,
  certPem: string,
  keyPem: string,
): Promise<void> {
  await withTimeout(
    apiSendJson<null>(
      "POST",
      `${LISTENERS_PATH}/${encodeURIComponent(name)}/tls-cert`,
      { cert_pem: certPem, key_pem: keyPem },
    ),
    ACTION_TIMEOUT_MS,
  );
}

/** 启动监听器；成功返回更新后的摘要。 */
export async function startListener(name: string): Promise<ApiListenerSummary> {
  return withTimeout(
    apiSendJson<ApiListenerSummary>(
      "PUT",
      `${LISTENERS_PATH}/${encodeURIComponent(name)}/start`,
    ),
    ACTION_TIMEOUT_MS,
  );
}

/** 停止监听器；成功返回更新后的摘要。 */
export async function stopListener(name: string): Promise<ApiListenerSummary> {
  return withTimeout(
    apiSendJson<ApiListenerSummary>(
      "PUT",
      `${LISTENERS_PATH}/${encodeURIComponent(name)}/stop`,
    ),
    ACTION_TIMEOUT_MS,
  );
}

/** 删除监听器；teamserver 返回 204 空响应体。 */
export async function deleteListener(name: string): Promise<void> {
  await withTimeout(
    apiSendJson<null>("DELETE", `${LISTENERS_PATH}/${encodeURIComponent(name)}`),
    ACTION_TIMEOUT_MS,
  );
}

/**
 * 解析 Rust 代理层返回的错误文本。
 *
 * Rust 侧格式固定为：`{url} returned HTTP {status}: {body}`，其中 body 通常是
 * teamserver 的 `{"error":{"code":"...","message":"..."}}`。解析失败时保留原文，
 * 避免吞掉真正的网络/证书错误。
 */
export function parseListenerError(error: unknown): ListenerErrorDetail {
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
  listener_already_exists: "监听器名称已存在",
  listener_not_found: "监听器不存在，可能已被删除",
  listener_already_running: "监听器已经在运行",
  listener_not_running: "监听器当前未运行",
  listener_invalid_config: "监听器配置无效",
  listener_start_failed: "监听器启动失败",
  listener_duplicate_endpoint: "该端点已被其他监听器占用",
  listener_tls_cert_error: "证书无效、已过期或与私钥不匹配",
  listener_not_tls: "只有运行中的 HTTPS 监听器支持热加载证书",
  unauthorized: "没有权限执行该操作，请检查 API Key",
  forbidden: "当前 API Key 角色无权管理监听器",
};

/** 把任意写操作错误转成适合 Toast 展示的一行中文。 */
export function listenerErrorMessage(error: unknown): string {
  const detail = parseListenerError(error);
  if (detail.status === 401 || detail.status === 403) {
    return ERROR_LABELS.unauthorized;
  }
  const label = detail.code ? ERROR_LABELS[detail.code] : undefined;
  if (!label) {
    return detail.message || "操作失败";
  }
  // 配置/启动类错误需要保留具体原因，重复名/状态类错误只显示结论即可。
  if (
    detail.code === "listener_invalid_config" ||
    detail.code === "listener_start_failed" ||
    detail.code === "listener_duplicate_endpoint" ||
    detail.code === "listener_tls_cert_error"
  ) {
    return `${label}：${detail.message}`;
  }
  return label;
}