// 凭证展示辅助：把 teamserver 的原始字段翻译成表格/详情需要的文案。
//
// 凭证内容默认脱敏；只有用户主动点击「显示明文」时才渲染 content。
import { formatDateTime, formatRelativeTime } from "./timeFormat";
import type { ApiCredentialSummary } from "./credentialTypes";

/** 外部导入凭证固定归属的合成 agent id（后端常量 IMPORT_AGENT_ID）。 */
const IMPORT_AGENT_ID = "524E5843";

/** 外部导入来源的显示名。 */
const IMPORT_SOURCE_LABEL = "外部导入";

/** 真实 agent 来源的前缀。 */
const AGENT_SOURCE_PREFIX = "Agent ";

/** 空值统一占位符。 */
const EMPTY_TEXT = "—";

/** 脱敏后的固定圆点数量；不暴露明文长度。 */
const MASKED_SECRET = "••••••••";

/**
 * 读取 metadata 中的文本值。
 *
 * @param metadata 后端返回的任意 JSON 对象
 * @param key 字段名
 * @returns 非空字符串；数字转字符串；其余返回 null
 */
export function metadataText(
  metadata: Record<string, unknown> | null,
  key: string,
): string | null {
  const value = metadata?.[key];
  if (typeof value === "string" && value.trim()) return value.trim();
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return null;
}

/** 来源主体：外部导入显示固定文案，其余显示 agent id。 */
export function credentialSourceLabel(agentId: string): string {
  return agentId.toUpperCase() === IMPORT_AGENT_ID
    ? IMPORT_SOURCE_LABEL
    : `${AGENT_SOURCE_PREFIX}${agentId}`;
}

/** 来源副文案：协议 + 主机 + 端口，缺失时给出明确说明。 */
export function credentialSourceDetail(credential: ApiCredentialSummary): string {
  const protocol = metadataText(credential.metadata, "protocol");
  const host = metadataText(credential.metadata, "host");
  const port = metadataText(credential.metadata, "port");
  const endpoint = host ? (port ? `${host}:${port}` : host) : null;
  if (protocol && endpoint) return `${protocol} · ${endpoint}`;
  if (protocol) return protocol;
  if (endpoint) return endpoint;
  return "无来源信息";
}

/** 操作员：优先列表字段，其次 metadata.operator；都没有时显示占位符。 */
export function credentialOperator(credential: ApiCredentialSummary): string {
  const direct = credential.operator?.trim();
  if (direct) return direct;
  return metadataText(credential.metadata, "operator") ?? EMPTY_TEXT;
}

/** 命中规则：空值显示「未分类」。 */
export function credentialPattern(credential: ApiCredentialSummary): string {
  const pattern = credential.pattern?.trim();
  return pattern ? pattern : "未分类";
}

/** 密钥类型：password / hash / key 等；缺失显示占位符。 */
export function credentialSecretKind(credential: ApiCredentialSummary): string {
  return metadataText(credential.metadata, "secret_kind") ?? EMPTY_TEXT;
}

/** 捕获时间主文案：本地绝对时间。 */
export function credentialCapturedAt(credential: ApiCredentialSummary): string {
  return formatDateTime(credential.captured_at);
}

/** 捕获时间副文案：相对时间。 */
export function credentialCapturedAgo(credential: ApiCredentialSummary): string {
  return formatRelativeTime(credential.captured_at);
}

/** 是否包含可展示的明文。 */
export function hasCredentialContent(credential: ApiCredentialSummary): boolean {
  return typeof credential.content === "string" && credential.content.length > 0;
}

/** 脱敏展示值；没有内容时说明原因。 */
export function maskedCredentialContent(credential: ApiCredentialSummary): string {
  return hasCredentialContent(credential) ? MASKED_SECRET : "无内容";
}

/** 详情页明文；没有内容时返回说明文案。 */
export function plainCredentialContent(credential: ApiCredentialSummary): string {
  return hasCredentialContent(credential) ? credential.content ?? "" : "无内容";
}

/** metadata 的键值对列表，按字段名排序，便于稳定渲染。 */
export function metadataEntries(
  metadata: Record<string, unknown> | null,
): { key: string; value: string }[] {
  if (!metadata) return [];
  return Object.entries(metadata)
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([key, value]) => ({ key, value: renderMetadataValue(value) }));
}

/** 把任意 JSON 值渲染成一行文本；对象/数组使用紧凑 JSON。 */
function renderMetadataValue(value: unknown): string {
  if (value === null || value === undefined) return EMPTY_TEXT;
  if (typeof value === "string") return value.trim() ? value : EMPTY_TEXT;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}