// 操作员接口类型：与 teamserver `GET /api/v1/operators`、`/profile` 等接口一一对应。
// 角色字段由 common 的 OperatorRole 序列化为 PascalCase，前端必须按原值比较。

/** 操作员角色；取值必须与 teamserver 序列化结果完全一致。 */
export type OperatorRole = "Admin" | "Operator" | "Analyst";

/** `GET /api/v1/operators` 的单条记录。 */
export interface ApiOperatorSummary {
  /** 操作员用户名，teamserver 内唯一 */
  username: string;
  /** 角色：Admin / Operator / Analyst */
  role: OperatorRole;
  /** 当前是否有已建立的 WebSocket 会话 */
  online: boolean;
  /** 最近一次登录时间（RFC3339）；从未登录为 null */
  last_seen: string | null;
}

/** `GET /api/v1/operators/active` 的单条记录。 */
export interface ApiActiveOperator {
  /** 操作员用户名 */
  username: string;
  /** 会话建立时间（RFC3339） */
  connect_time: string;
  /** 对端地址，含端口 */
  remote_addr: string;
}

/** `GET /api/v1/operators/whoami` 的响应。 */
export interface ApiWhoami {
  /** 当前 API Key 的标识名 */
  name: string;
  /** 当前 API Key 的角色 */
  role: OperatorRole;
  /** 鉴权方式：api_key / session 等 */
  auth_method: string;
}

/** `/profile` 中的操作员条目；配置文件内置账号不能在运行时修改。 */
export interface ApiProfileOperator {
  /** 操作员用户名 */
  name: string;
  /** 角色原始字符串 */
  role: string;
  /** 是否在 profile 中配置了密码 */
  has_password: boolean;
}

/** `/profile` 的裁剪视图：本页只关心操作员名单。 */
export interface ApiProfile {
  /** 配置文件内置的操作员列表 */
  operators: ApiProfileOperator[];
}

/** `POST /api/v1/operators` 的响应：teamserver 只回显用户名与角色。 */
export interface ApiCreatedOperator {
  /** 新建的操作员用户名 */
  username: string;
  /** 新建时指定的角色 */
  role: OperatorRole;
}

/** `POST /api/v1/operators/{username}/logout` 的响应。 */
export interface ApiOperatorLogout {
  /** 被强制下线的操作员 */
  username: string;
  /** 本次撤销的在线会话数量 */
  revoked_sessions: number;
}
