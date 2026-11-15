// 凭证仓库类型定义：字段与 `credential_list` / `credential_show` 命令的返回结构一一对应。
// 后端返回的 content 是明文，界面必须默认脱敏，只有用户主动点击后才展示。

/** 凭证列表与详情共用的一条记录。 */
export interface ApiCredentialSummary {
  /** 数据库主键，详情接口用它定位 */
  id: number;
  /** 来源 agent id，8 位大写十六进制；外部导入固定为 524E5843 */
  agent_id: string;
  /** 凭证主体名称，例如 CORP\\jdoe */
  name: string;
  /** 捕获时间，RFC 3339 字符串 */
  captured_at: string;
  /** 捕获该凭证的操作员；外部导入时为 API Key 标识 */
  operator: string | null;
  /** 触发捕获的命令行 */
  command_line: string | null;
  /** 关联任务 id */
  task_id: string | null;
  /** 命中规则，例如 password */
  pattern: string | null;
  /** 凭证明文；可能为 null */
  content: string | null;
  /** 结构化元数据，包含 host/protocol/port/domain/secret_kind 等 */
  metadata: Record<string, unknown> | null;
}

/** 凭证分页响应。 */
export interface ApiCredentialPage {
  /** 符合筛选条件的总条数 */
  total: number;
  /** 本页请求的条数上限 */
  limit: number;
  /** 本页跳过的条数 */
  offset: number;
  /** 当前页记录，按 id 从新到旧 */
  items: ApiCredentialSummary[];
}

/** 列表查询条件；空字符串表示不筛选。 */
export interface CredentialQuery {
  /** 名称模糊匹配 */
  name: string;
  /** 操作员模糊匹配 */
  operator: string;
  /** 每页条数 */
  limit: number;
  /** 跳过的条数 */
  offset: number;
}

/** 导入表单的提交值；端口保持字符串，提交前再校验并转数字。 */
export interface CredentialImportInput {
  /** 凭证主体名称 */
  name: string;
  /** 凭证明文或哈希 */
  content: string;
  /** 密钥类型，写入 metadata.secret_kind */
  secretKind: string;
  /** 来源主机 */
  host: string;
  /** 来源协议 */
  protocol: string;
  /** 来源端口，空字符串表示不填 */
  port: string;
  /** AD 域 */
  domain: string;
}

/** `credential_create` 成功后的返回结构。 */
export interface ApiCreatedCredential {
  /** 新记录主键 */
  id: number;
  /** 固定为合成导入 agent 524E5843 */
  agent_id: string;
  /** 写入后的名称 */
  name: string;
  /** 写入时间 */
  captured_at: string;
}