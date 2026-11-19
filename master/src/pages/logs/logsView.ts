// 运行日志页的常量与展示映射：轮询节奏、缓冲上限、级别页签顺序、错误文案转换。
//
// 这些值都只影响本页的呈现与轮询节奏，与日志文件格式无关，
// 因此单独放在页面目录下，页面组件只负责状态与数据流。

import type { LevelFilter } from "../../lib/logsApi";

/** 缓冲区上限：只留最近 5000 行，防止长时间跟随让内存无上限增长。 */
export const MAX_BUFFER_LINES = 5000;

/** 增量轮询间隔（毫秒）。 */
export const POLL_INTERVAL_MS = 2000;

/** 日志文件列表刷新间隔（毫秒）：新文件落盘后最迟 10 秒出现在下拉框。 */
export const FILE_REFRESH_MS = 10000;

/** 单轮最多连续读取次数：truncated 时快速追平，又不至于长期占住 IPC。 */
export const MAX_DRAIN_ROUNDS = 3;

/** 距底部多少像素内仍视为「跟随中」。 */
export const NEAR_BOTTOM_PX = 24;

/** 级别页签：顺序即按钮顺序；TRACE 只在「全部」下可见。 */
export const LEVEL_TABS: { key: LevelFilter; label: string }[] = [
  { key: "ALL", label: "全部" },
  { key: "INFO", label: "INFO" },
  { key: "WARN", label: "WARN" },
  { key: "ERROR", label: "ERROR" },
  { key: "DEBUG", label: "DEBUG" },
];

/** 把错误对象转成可展示文案。 */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
