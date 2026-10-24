// 关于页使用的 profile 接口类型。
//
// 对应 teamserver `GET /api/v1/profile`（证据：teamserver/src/api/profile.rs:93-104）。
// 该接口只允许 Admin 角色的 API Key 访问，且每次调用都会写一条 `profile.show`
// 审计记录，因此前端只在进入关于页时请求一次，绝不轮询。

/** 脱敏后的操作员条目：不含密码。 */
export interface ApiProfileOperator {
  /** 登录名 */
  name: string;
  /** 角色：Admin / Operator / Analyst */
  role: string;
  /** 是否配置了密码 */
  has_password: boolean;
}

/** 脱敏后的 API Key 条目：不含密钥正文。 */
export interface ApiProfileApiKey {
  /** 密钥标识名 */
  name: string;
  /** 该密钥的角色 */
  role: string;
}

/** profile 中的 HTTP/HTTPS 监听器摘要。 */
export interface ApiProfileHttpListener {
  name: string;
  /** 已按 secure 归一成 http 或 https */
  protocol: string;
  host_bind: string;
  port_bind: number;
  /** 回连端口；未单独配置时为 null */
  port_conn: number | null;
  hosts: string[];
  secure: boolean;
}

/** profile 中的 SMB 监听器摘要。 */
export interface ApiProfileSmbListener {
  name: string;
  protocol: string;
  pipe_name: string;
}

/** profile 中的 DNS 监听器摘要。 */
export interface ApiProfileDnsListener {
  name: string;
  protocol: string;
  host_bind: string;
  port_bind: number;
  domain: string;
}

/** profile 中的 External 监听器摘要。 */
export interface ApiProfileExternalListener {
  name: string;
  protocol: string;
  endpoint: string;
}

/** 四类监听器的分组摘要。 */
export interface ApiProfileListeners {
  http: ApiProfileHttpListener[];
  smb: ApiProfileSmbListener[];
  dns: ApiProfileDnsListener[];
  external: ApiProfileExternalListener[];
}

/** Demon 默认参数。 */
export interface ApiProfileDemon {
  /** 默认睡眠秒数；profile 未设置时为 null */
  sleep: number | null;
  /** 默认抖动百分比；profile 未设置时为 null */
  jitter: number | null;
  indirect_syscall: boolean;
  stack_duplication: boolean;
  /** 睡眠混淆技术名；未配置时为 null */
  sleep_technique: string | null;
}

/** Webhook 配置状态，只暴露是否配置，不含地址。 */
export interface ApiProfileWebhook {
  discord_configured: boolean;
}

/** `GET /api/v1/profile` 的响应。 */
export interface ApiProfileResponse {
  /** 当前生效的 profile 文件路径 */
  path: string;
  /** teamserver 绑定主机 */
  host: string;
  /** teamserver 绑定端口 */
  port: number;
  operators: ApiProfileOperator[];
  api_keys: ApiProfileApiKey[];
  /** 每分钟请求上限；未配置 API 段时为 null */
  api_rate_limit_per_minute: number | null;
  listeners: ApiProfileListeners;
  demon: ApiProfileDemon;
  /** 是否以 Windows 服务方式安装 */
  service_configured: boolean;
  /** 未配置 webhook 时为 null */
  webhook: ApiProfileWebhook | null;
}