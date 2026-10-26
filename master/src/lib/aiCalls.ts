// AI 运行面板的命令封装与纯函数。
//
// 面板只读：列出最近调用、按句柄分页读取外置结果、读取写工具开关。
// 任何决策动作仍走 `aiApprovals.ts`，这里不提供批准/拒绝入口。
import { tauriInvoke } from "./apiClient.ts";
import type { AiConfig, ApiCallRecord, CallListResult, ResultPage } from "./aiCallTypes";

/** 面板展示的调用条数：产品要求「最近 20 条」。 */
export const CALL_FETCH_LIMIT = 20;

/**
 * 单次扫描条数：先多取再按写工具开关过滤，保证过滤后仍有 20 条可显示。
 *
 * 200 与 `ai-core::call_log::MAX_LIST_LIMIT` 一致，也是后端允许的上限；
 * 改成更大值会被后端拒绝。
 */
export const CALL_SCAN_LIMIT = 200;

/** 结果分页大小：与 `ai-core` 的 `MAX_PAGE_BYTES` 一致（16 KiB）。 */
export const RESULT_PAGE_BYTES = 16 * 1024;

/** 结果分页模式：按行分页，界面不会出现半行。 */
export const RESULT_PAGE_MODE = "lines";

/** 调用状态 → 中文文案。未知状态原样返回，便于排障。 */
export function callStatusLabel(status: string): string {
  switch (status) {
    case "ok":
      return "成功";
    case "error":
      return "失败";
    default:
      return status || "未知";
  }
}

/**
 * 耗时格式化：1 秒以内保留毫秒，超过后换算成秒并保留 1 位小数。
 * @param durationMs 耗时（毫秒），负数按 0 处理
 */
export function formatDuration(durationMs: number): string {
  const value = Number.isFinite(durationMs) ? Math.max(0, Math.round(durationMs)) : 0;
  if (value < 1000) return `${value} ms`;
  return `${(value / 1000).toFixed(1)} s`;
}

/** 是否写工具调用。 */
export function isWriteCall(call: ApiCallRecord): boolean {
  return call.write;
}

/**
 * 按写工具开关过滤调用记录。
 *
 * 关闭写工具时，历史里的写调用也不展示：面板要与当前策略一致，
 * 不能让操作员误以为模型现在仍有写权限。
 */
export function filterCallsByWriteTools(
  calls: ApiCallRecord[],
  writeTools: boolean,
): ApiCallRecord[] {
  return writeTools ? calls : calls.filter((call) => !call.write);
}

/** 最近调用列表。 */
export async function listCalls(limit: number = CALL_FETCH_LIMIT): Promise<CallListResult> {
  return tauriInvoke<CallListResult>("ai_calls_list", { limit });
}

/** 外置结果分页读取参数。 */
export interface ReadResultInput {
  /** 结果句柄，必须以 `rc://result/` 开头。 */
  handle: string;
  /** 起始字节偏移，缺省 0。 */
  offset?: number;
  /** 本页字节上限，缺省 16 KiB。 */
  limit?: number;
  /** bytes 或 lines，缺省 lines。 */
  mode?: string;
  /** 操作员；省略则由 Rust 侧读取环境变量。 */
  operator?: string;
}

/** 按句柄读取外置结果的一页。 */
export async function readResult(input: ReadResultInput): Promise<ResultPage> {
  return tauriInvoke<ResultPage>("ai_result_read", {
    handle: input.handle,
    offset: input.offset,
    limit: input.limit ?? RESULT_PAGE_BYTES,
    mode: input.mode ?? RESULT_PAGE_MODE,
    operator: input.operator,
  });
}

/** 读取面板配置（写工具开关）。 */
export async function loadAiConfig(): Promise<AiConfig> {
  return tauriInvoke<AiConfig>("ai_config");
}
