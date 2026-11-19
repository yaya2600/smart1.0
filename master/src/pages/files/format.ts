//! 文件页的格式化与展示辅助：纯函数，不依赖 React 与 Tauri。

/** 传输历史表格列数，用于空表占位。 */
export const TRANSFER_COLUMN_COUNT = 7;

/** 模块内自增序号：与时间戳、随机串共同组成历史记录 id。 */
let transferSequence = 0;

/** 生成一条历史记录 id；不依赖 crypto，保证 WebView 与测试环境一致。 */
export function nextTransferId(): string {
  transferSequence += 1;
  const random = Math.random().toString(36).slice(2, 8);
  return `${Date.now().toString(36)}-${transferSequence}-${random}`;
}

/** 本地文件系统错误转成可读文案：Tauri 命令可能直接抛字符串。 */
export function describeLocalError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  return "本地文件系统操作失败";
}

/** 补零到两位，供时间格式化复用。 */
function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/** 本地修改时间格式化为 `MM-DD HH:mm`；取不到时显示占位符。 */
export function formatLocalTime(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms)) return "—";
  const date = new Date(ms);
  return `${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
}

/**
 * 传输历史时间格式化为 `MM-DD HH:mm:ss`。
 *
 * 入参是本地记录里的 Unix 毫秒数；非有限值显示占位符，
 * 不把 `Invalid Date` 暴露给用户。
 */
export function formatHistoryTime(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms)) return "—";
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "—";
  return `${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
}

/** 传输状态的中文标签；未知状态原样返回，避免新状态上线后界面显示空白。 */
const TRANSFER_STATUS_LABELS: Record<string, string> = {
  // 正常结束
  success: "成功",
  // 出错结束
  failed: "失败",
};

/** 状态徽标的中文文案；未知状态原样返回。 */
export function transferStatusLabel(status: string): string {
  return TRANSFER_STATUS_LABELS[status] ?? status;
}
