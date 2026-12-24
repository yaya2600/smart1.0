// 监听器接口类型：与 Core 的 listener_list 返回形状一一对应。
// 当前只保留 HTTP 一种监听器协议，内层 config 仍采用可选字段的宽松结构，
// 便于兼容旧服务端以及后续字段扩展。

/** 监听器运行状态；与 Rust 侧 ListenerStatus 的序列化字符串一致。 */
export type ListenerStateStatus = "Created" | "Running" | "Stopped" | "Error" | string;

/** 监听器持久化状态。 */
export interface ApiListenerState {
  /** 当前状态：Created / Running / Stopped / Error */
  status: ListenerStateStatus;
  /** 最近一次启动或运行错误；null 表示无错误 */
  last_error: string | null;
}

/** HTTPS 监听器使用的 PEM 证书与私钥文件路径。 */
export interface ApiListenerTlsPaths {
  /** PEM 证书文件路径 */
  cert?: string;
  /** PEM 私钥文件路径 */
  key?: string;
}

/** 监听器配置的内层字段：缺失时前端显示占位符。 */
export interface ApiListenerRuntimeConfig {
  /** 监听器名（与顶层 name 一致） */
  name?: string;
  /** HTTP：回连主机列表 */
  hosts?: string[];
  /** HTTP：本地绑定地址 */
  host_bind?: string;
  /** HTTP：主机轮询策略 */
  host_rotation?: string;
  /** HTTP：本地绑定端口 */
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
  /** HTTP：TLS 证书与私钥路径；缺省时由 Core 生成运行时自签证书 */
  cert?: ApiListenerTlsPaths | null;
  /** HTTP：是否抑制 OPSEC 警告 */
  suppress_opsec_warnings?: boolean;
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

/** HTTPS 监听器的 X.509 证书元信息摘要（由后端实时解析磁盘 PEM 证书返回）。 */
export interface ApiListenerTlsCertInfo {
  /** 证书来源：self_signed（自签/托管）或 custom（用户自定义/正式 CA） */
  source: "self_signed" | "custom" | string;
  /** 证书文件路径 */
  cert_path?: string | null;
  /** 证书主题 DN */
  subject: string;
  /** 证书签发者 DN */
  issuer: string;
  /** 是否自签证书 */
  self_signed: boolean;
  /** 生效时间（RFC 3339） */
  not_before: string;
  /** 过期时间（RFC 3339） */
  not_after: string;
  /** 剩余有效天数（<=0 表示已过期） */
  days_remaining: number;
  /** 证书 DER 的 SHA-256 指纹（大写冒号分隔） */
  sha256_fingerprint: string;
  /** SAN 列表（DNS / IP） */
  sans: string[];
}

/** `GET /api/v1/listeners` 的单条记录。 */
export interface ApiListenerSummary {
  /** 监听器名，例如 default */
  name: string;
  /** 传输协议：当前仅 http */
  protocol: string;
  /** 运行状态 */
  state: ApiListenerState;
  /** 完整配置；旧版本服务端可能缺省 */
  config?: ApiListenerConfigEnvelope;
  /** HTTPS 监听器解析出的 TLS 证书详情；明文 HTTP 或未落盘时缺失 */
  tls_cert?: ApiListenerTlsCertInfo | null;
}
