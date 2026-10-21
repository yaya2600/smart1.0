// 监听器接口类型：与 teamserver `GET /api/v1/listeners` 的 JSON 形状一一对应。
// 不同协议的 config 字段不同（HTTP / SMB / DNS / External），
// 因此内层 config 采用「公共字段 + 可选字段」的宽松结构，页面按协议取值。

/** 监听器运行状态；与 Rust 侧 ListenerStatus 的序列化字符串一致。 */
export type ListenerStateStatus = "Created" | "Running" | "Stopped" | "Error" | string;

/** 监听器持久化状态。 */
export interface ApiListenerState {
  /** 当前状态：Created / Running / Stopped / Error */
  status: ListenerStateStatus;
  /** 最近一次启动或运行错误；null 表示无错误 */
  last_error: string | null;
}

/** 监听器配置的内层字段：按协议可选，缺失时前端显示占位符。 */
export interface ApiListenerRuntimeConfig {
  /** 监听器名（与顶层 name 一致） */
  name?: string;
  /** HTTP：回连主机列表 */
  hosts?: string[];
  /** HTTP/DNS：本地绑定地址 */
  host_bind?: string;
  /** HTTP：主机轮询策略 */
  host_rotation?: string;
  /** HTTP/DNS：本地绑定端口 */
  port_bind?: number;
  /** HTTP：agent 回连端口 */
  port_conn?: number;
  /** HTTP：是否位于重定向器之后 */
  behind_redirector?: boolean;
  /** HTTP：附加响应头 */
  headers?: string[];
  /** HTTP：URI 列表 */
  uris?: string[];
  /** HTTP：是否启用 TLS */
  secure?: boolean;
  /** HTTP：是否兼容旧版协议 */
  legacy_mode?: boolean;
  /** HTTP/DNS：是否抑制 OPSEC 警告 */
  suppress_opsec_warnings?: boolean;
  /** SMB：命名管道名 */
  pipe_name?: string;
  /** DNS：C2 域名后缀 */
  domain?: string;
  /** DNS：启用的记录类型 */
  record_types?: string[];
  /** External：外部服务地址 */
  endpoint?: string;
  /** 预留：服务端新增字段不导致类型错误 */
  [key: string]: unknown;
}

/** 监听器配置外层：protocol 与内层 config 的包装。 */
export interface ApiListenerConfigEnvelope {
  /** 配置协议名，通常与顶层 protocol 一致 */
  protocol?: string;
  /** 协议专属配置 */
  config?: ApiListenerRuntimeConfig;
}

/** `GET /api/v1/listeners` 的单条记录。 */
export interface ApiListenerSummary {
  /** 监听器名，例如 default */
  name: string;
  /** 传输协议：http / smb / dns / external */
  protocol: string;
  /** 运行状态 */
  state: ApiListenerState;
  /** 完整配置；旧版本服务端可能缺省 */
  config?: ApiListenerConfigEnvelope;
}