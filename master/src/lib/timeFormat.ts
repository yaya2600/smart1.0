// 时间格式化：凭证捕获时间与审计发生时间共用。
//
// teamserver 返回 RFC 3339 且带 7 位小数（例如 2026-10-19T08:11:48.8206428Z）。
// 部分浏览器只接受 3 位毫秒，因此解析前先截断多余小数位。

/** 1 秒的毫秒数。 */
const SECOND_MS = 1_000;
/** 1 分钟的毫秒数。 */
const MINUTE_MS = 60 * SECOND_MS;
/** 1 小时的毫秒数。 */
const HOUR_MS = 60 * MINUTE_MS;
/** 1 天的毫秒数。 */
const DAY_MS = 24 * HOUR_MS;
/** 相对时间最多显示到 7 天，再久直接显示日期。 */
const RELATIVE_DAYS = 7;

/** 空值统一占位符，避免表格出现空白单元格。 */
const EMPTY_TEXT = "—";

/** 数字补零到两位。 */
function pad(value: number): string {
  return String(value).padStart(2, "0");
}

/**
 * RFC 3339 → 毫秒时间戳。
 *
 * @param value 服务端时间字符串；null 或空串返回 null
 * @returns 毫秒时间戳；无法解析返回 null
 */
export function parseRfc3339(value: string | null): number | null {
  if (value === null || !value.trim()) return null;
  // 截断到毫秒，兼容只接受 3 位小数的浏览器实现。
  const normalized = value.replace(/(\.\d{3})\d+/, "$1");
  const millis = Date.parse(normalized);
  return Number.isNaN(millis) ? null : millis;
}

/**
 * RFC 3339 → 本地绝对时间 `YYYY-MM-DD HH:mm:ss`。
 *
 * @param value 服务端时间字符串
 * @returns 本地时间文案；空值或非法值返回占位符
 */
export function formatDateTime(value: string | null): string {
  const millis = parseRfc3339(value);
  if (millis === null) return EMPTY_TEXT;
  const date = new Date(millis);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/**
 * RFC 3339 → 相对时间文案。
 *
 * @param value 服务端时间字符串
 * @param now 当前时间戳，默认取系统时间；测试可注入固定值
 * @returns 「刚刚 / N 分钟前 / N 小时前 / N 天前 / 日期」
 */
export function formatRelativeTime(value: string | null, now: number = Date.now()): string {
  const millis = parseRfc3339(value);
  if (millis === null) return EMPTY_TEXT;
  const diff = now - millis;
  // 客户端与服务端时钟可能有几秒偏差，负数按“刚刚”处理。
  if (diff < MINUTE_MS) return "刚刚";
  if (diff < HOUR_MS) return `${Math.floor(diff / MINUTE_MS)} 分钟前`;
  if (diff < DAY_MS) return `${Math.floor(diff / HOUR_MS)} 小时前`;
  if (diff < RELATIVE_DAYS * DAY_MS) return `${Math.floor(diff / DAY_MS)} 天前`;
  const date = new Date(millis);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}