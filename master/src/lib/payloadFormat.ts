// 载荷展示格式化：字节数、agent 类型识别、构建状态文案。
// 纯函数，不依赖 React 与 Tauri，便于单元测试锁定边界行为。
import { formatDateTime, formatRelativeTime } from "./timeFormat.ts";
import type { PayloadAgent } from "./payloadTypes.ts";

/** 空值统一占位符，避免表格出现空白单元格。 */
const EMPTY_TEXT = "—";

/** 字节单位表，按 1024 进制递增。 */
const BYTE_UNITS = ["B", "KB", "MB", "GB", "TB"] as const;

/** 相邻单位之间的换算基数。 */
const BYTE_STEP = 1024;

/** agent 识别顺序：必须按前缀长度从长到短无关，四个名字互不为前缀，顺序仅影响稳定性。 */
export const AGENT_ORDER: PayloadAgent[] = ["demon", "archon", "phantom", "specter"];

/** agent 小写类型 → 界面显示名。 */
export const AGENT_LABELS: Record<PayloadAgent, string> = {
  demon: "Demon",
  archon: "Archon",
  phantom: "Phantom",
  specter: "Specter",
};

/**
 * 字节数 → 人类可读文案。
 *
 * @param bytes 字节数；null / 负数 / 非有限值返回占位符
 * @returns 例如 `512 B`、`1.2 MB`
 */
export function formatBytes(bytes: number | null): string {
  if (bytes === null || !Number.isFinite(bytes) || bytes < 0) return EMPTY_TEXT;
  if (bytes < BYTE_STEP) return `${Math.round(bytes)} B`;
  let value = bytes;
  let unit = 0;
  while (value >= BYTE_STEP && unit < BYTE_UNITS.length - 1) {
    value /= BYTE_STEP;
    unit += 1;
  }
  // 三位数以上不再保留小数，避免 `1023.9 KB` 这类宽度抖动
  const digits = value >= 100 ? 0 : 1;
  return `${value.toFixed(digits)} ${BYTE_UNITS[unit]}`;
}

/**
 * 从产物文件名识别 agent 类型。
 *
 * teamserver 的命名规则是 `{agent}{arch}.{ext}`，例如 `specter.x64.exe`。
 *
 * @param name 产物文件名
 * @returns 识别出的 agent；无法识别返回 null
 */
export function payloadAgentFromName(name: string): PayloadAgent | null {
  const lower = name.trim().toLowerCase();
  for (const agent of AGENT_ORDER) {
    if (lower.startsWith(agent)) return agent;
  }
  return null;
}

/** 产物文件名 → 界面显示名；无法识别时显示「未知」。 */
export function payloadAgentLabel(name: string): string {
  const agent = payloadAgentFromName(name);
  return agent === null ? "未知" : AGENT_LABELS[agent];
}

/** 格式字段 → 大写标签，例如 `exe` → `EXE`。 */
export function formatLabel(format: string): string {
  return format.trim().toUpperCase() || EMPTY_TEXT;
}

/** 架构字段 → 中文说明。 */
export function archLabel(arch: string): string {
  if (arch === "x64") return "x64 · 64 位";
  if (arch === "x86") return "x86 · 32 位";
  return arch || EMPTY_TEXT;
}

/** 构建时间 → 表格主文案（相对时间）。 */
export function builtAtText(value: string): string {
  return formatRelativeTime(value);
}

/** 构建时间 → 悬停提示（绝对时间）。 */
export function builtAtTitle(value: string): string {
  return formatDateTime(value);
}

/** 构建任务状态 → 中文文案与语气。 */
export function jobStatusLabel(status: string): { label: string; tone: "idle" | "ok" | "bad" } {
  if (status === "done") return { label: "构建完成", tone: "ok" };
  if (status === "error") return { label: "构建失败", tone: "bad" };
  if (status === "running") return { label: "正在编译", tone: "idle" };
  return { label: "排队中", tone: "idle" };
}