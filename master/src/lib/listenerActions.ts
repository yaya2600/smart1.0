// 监听器写操作：新建、启停、改配置、删除、证书热加载。
//
// v2 单进程后不再有 REST：所有写操作都经 Tauri command（见 lib/commands.ts）
// 直调 Rust 侧 Core。当前开放的六个命令：
// - listener_list       读列表（由 useListeners 调用）
// - listener_create     新建
// - listener_toggle     启动 / 停止
// - listener_update     整体替换配置
// - listener_delete     删除（运行中的先停）
// - listener_reload_tls 热加载 HTTPS 证书
import {
  listenerCreate,
  listenerDelete,
  listenerReloadTls,
  listenerToggle,
  listenerUpdate,
  withTimeout,
} from "./commands";
import type { ApiListenerSummary } from "./listenerTypes";

/**
 * 行内写操作种类，用于按钮防连点与文案切换。
 *
 * - start：启动监听器
 * - stop：停止监听器
 * - delete：删除监听器（先自动停止，再删库）
 * - reload：热加载 HTTPS 证书
 */
export type ListenerActionKind = "start" | "stop" | "delete" | "reload";

/** 新建监听器时可选的协议档位；HTTP 与 HTTPS 最终都映射到 Core 的 http。 */
export type ListenerProtocolChoice = "https" | "http";

/** 新建监听器表单提交的原始输入；端口保留字符串，交给校验与 payload 构造处理。 */
export interface ListenerCreateInput {
  /** 监听器唯一名称 */
  name: string;
  /** 界面协议档位 */
  protocol: ListenerProtocolChoice;
  /** HTTP 本地绑定地址 */
  hostBind: string;
  /** HTTP 本地绑定端口（字符串形式） */
  portBind: string;
  /** HTTP 回连主机，多个用逗号分隔 */
  callbackHost: string;
}

/** 写请求超时，单位毫秒。略大于 Rust 侧 10 秒，让 Rust 的错误先返回。 */
const ACTION_TIMEOUT_MS = 12_000;

/** 回连主机缺省值：本机回环，适合当前单机验证环境。 */
const DEFAULT_CALLBACK_HOST = "127.0.0.1";

/** 主机轮询策略缺省值：与 Core 现有 default 监听器保持一致。 */
const DEFAULT_HOST_ROTATION = "round-robin";

/** 错误响应中常见的稳定错误码。 */
export interface ListenerErrorDetail {
  /** 机器可读错误码；无法解析时为 null */
  code: string | null;
  /** 后端说明；无法解析时为原始错误文本 */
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

/** 把表单输入组装成 Core 的监听器配置体（协议外壳 + 内层 config）。 */
export function buildListenerPayload(input: ListenerCreateInput): Record<string, unknown> {
  const name = input.name.trim();
  const protocol = input.protocol;

  // HTTP 与 HTTPS 共用 Core 的 http 协议，secure 决定是否启用 TLS。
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
 * 创建监听器；成功返回 Core 生成的摘要。
 *
 * 命令契约（与 Rust 侧 `listener_create` 对齐）：
 * 入参是 `{ config }`，其中 `config` 就是上面组装出来的完整配置体；
 * 返回值是单条监听器摘要，形状与 `listener_list` 的数组元素一致。
 */
export async function createListener(input: ListenerCreateInput): Promise<ApiListenerSummary> {
  return withTimeout(
    listenerCreate<ApiListenerSummary>({ config: buildListenerPayload(input) }),
    ACTION_TIMEOUT_MS,
  );
}

/**
 * 启动监听器；成功返回更新后的摘要。
 *
 * 命令契约：`listener_toggle { listenerId, active }`。
 * 界面只有监听器名字，Rust 侧先按名字查、查不到再按 id 解析，所以这里直接传名字。
 */
export async function startListener(name: string): Promise<ApiListenerSummary> {
  return withTimeout(listenerToggle<ApiListenerSummary>(name, true), ACTION_TIMEOUT_MS);
}

/** 停止监听器；成功返回更新后的摘要。 */
export async function stopListener(name: string): Promise<ApiListenerSummary> {
  return withTimeout(listenerToggle<ApiListenerSummary>(name, false), ACTION_TIMEOUT_MS);
}

/**
 * 整体替换监听器配置；成功返回更新后的摘要。
 *
 * `config` 与新建时同形（`{ protocol, config: {...} }`），内层 `config.name`
 * 必须与 `name` 一致，否则 Core 会拒绝隐式改名。
 */
export async function updateListener(
  name: string,
  config: Record<string, unknown>,
): Promise<ApiListenerSummary> {
  return withTimeout(listenerUpdate<ApiListenerSummary>(name, config), ACTION_TIMEOUT_MS);
}

/** 删除结果：后端回显被删对象，便于前端直接从列表移除。 */
export interface ListenerDeleteResult {
  /** 被删除的监听器名 */
  name: string;
  /** 固定为 true；后端只在删除成功时返回 */
  deleted: boolean;
}

/** 删除监听器；运行中的会先被停止，再删库。 */
export async function deleteListener(name: string): Promise<ListenerDeleteResult> {
  return withTimeout(listenerDelete<ListenerDeleteResult>(name), ACTION_TIMEOUT_MS);
}

/** 证书热加载结果：后端回显 listener 名与完成标记。 */
export interface ListenerReloadTlsResult {
  /** 目标监听器名 */
  name: string;
  /** 固定为 true；后端只在热加载成功时返回 */
  reloaded: boolean;
}

/**
 * 热加载运行中 HTTPS 监听器的证书。
 *
 * 证书链与私钥都以 PEM 文本传入；解析、配对与过期校验由 Rust 传输层完成，
 * 失败时返回 `listener_tls_cert_error`。
 */
export async function reloadListenerTls(
  name: string,
  certPem: string,
  keyPem: string,
): Promise<ListenerReloadTlsResult> {
  return withTimeout(listenerReloadTls<ListenerReloadTlsResult>(name, certPem, keyPem), ACTION_TIMEOUT_MS);
}

/**
 * 解析 Tauri command 抛出的错误。
 *
 * 兼容三种形状：
 * 1. ToolError 序列化成 JSON 字符串 `{"code":"...","message":"..."}`；
 * 2. 外层再包一层 `{"error":{"code":"...","message":"..."}}`；
 * 3. 旧 REST 代理文本 `... returned HTTP 404: {...}`（历史日志里仍可能出现）。
 * 解析失败时保留原文，避免吞掉真正的网络/证书错误。
 */
export function parseListenerError(error: unknown): ListenerErrorDetail {
  const raw = error instanceof Error ? error.message : String(error);
  const legacy = /returned HTTP (\d+): ([\s\S]*)$/.exec(raw);
  const bodyText = legacy ? legacy[2] : raw;

  try {
    const parsed = JSON.parse(bodyText) as Record<string, unknown>;
    const nested =
      typeof parsed.error === "object" && parsed.error !== null
        ? (parsed.error as Record<string, unknown>)
        : parsed;
    const code = typeof nested.code === "string" ? nested.code : null;
    const message = typeof nested.message === "string" ? nested.message : bodyText;
    return { code, message };
  } catch {
    return { code: null, message: raw };
  }
}

/** 错误码 → 中文说明；没有匹配时使用后端原文。 */
const ERROR_LABELS: Record<string, string> = {
  NOT_IMPLEMENTED: "当前版本暂不支持该操作",
  listener_already_exists: "监听器名称已存在",
  listener_not_found: "监听器不存在，可能已被删除",
  listener_already_running: "监听器已经在运行",
  listener_not_running: "监听器当前未运行",
  listener_not_tls: "该监听器不是运行中的 HTTPS 监听器",
  listener_invalid_config: "监听器配置无效",
  listener_start_failed: "监听器启动失败",
  listener_duplicate_endpoint: "该端点已被其他监听器占用",
  listener_tls_cert_error: "证书无效、已过期或与私钥不匹配",
};

/** 把任意写操作错误转成适合 Toast 展示的一行中文。 */
export function listenerErrorMessage(error: unknown): string {
  const detail = parseListenerError(error);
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