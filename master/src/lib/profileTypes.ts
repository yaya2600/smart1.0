// 关于页使用的 profile 快照类型。
//
// 字段由 `commands/server.rs::server_profile` 直调 dispatch 层 `profile` 生成
// （证据：core/src/ai/tools/runtime 的会话命令实现）。
// 单用户模式下没有 RBAC：身份固定为本地管理员，快照不再返回操作员、API Key
// 与 Webhook 字段。本页只在进入关于页时读取一次，绝不轮询。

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

/** 监听器分组摘要：当前只有 HTTP 一类。 */
export interface ApiProfileListeners {
  http: ApiProfileHttpListener[];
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

/** `GET /api/v1/profile` 的响应。 */
export interface ApiProfileResponse {
  /** 当前生效的 profile 文件路径 */
  path: string;
  /** teamserver 绑定主机 */
  host: string;
  /** teamserver 绑定端口 */
  port: number;
  listeners: ApiProfileListeners;
  demon: ApiProfileDemon;
}
