//! 解析用的标量读取器：字符串 / 可空字符串 / 选择项 / 时间戳 / 计数。
//!
//! 单独成文件有两个原因：`parse.ts` 已经处在 300 行拆分债边缘，
//! 队列字段还要往里加；另外这些读取器只做类型收敛，不含业务语义，
//! 拆出来之后解析层看到的就是「读字段 → 组对象」两段。

/** 读取字符串字段；类型不符时返回 null。 */
export function readString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/**
 * 读取可空字符串字段；缺失或类型不符统一返回 null。
 * 与 readString 分开是为了让「真的没有值」和「值类型不对」走同一条路径。
 */
export function readNullableString(value: unknown): string | null {
  return value === null || value === undefined ? null : readString(value);
}

/**
 * 读取非空可选字符串；空串按未选择处理。
 * provider / model 用这个读取器：旧数据可能存了空白字符串，不能让界面
 * 把它当成有效的供应商 id。
 */
export function readSelection(value: unknown): string | null {
  const text = readNullableString(value);
  if (text === null) return null;
  const trimmed = text.trim();
  return trimmed ? trimmed : null;
}

/**
 * 读取时间戳；非法值回落到 fallback。
 * 只接受有限非负数并向下取整，防止手改 JSON 写入 NaN / Infinity 后排序错乱。
 */
export function readTimestamp(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : fallback;
}

/**
 * 读取可空时间戳；缺失或非法一律返回 null。
 *
 * 不能用 0 兜底：0 会被 Date 解释成 1970 年，界面显示「已用 56 年」。
 * 执行中的轮次与旧缓存本来就没有结束时间，null 才是正确语义。
 */
export function readNullableTimestamp(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : null;
}
/**
 * 读取 token 计数；只接受有限非负数并向下取整。
 * 负数与 NaN 一律按「没有这个字段」处理，避免进度条算出负宽度。
 */
export function readCount(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : undefined;
}
