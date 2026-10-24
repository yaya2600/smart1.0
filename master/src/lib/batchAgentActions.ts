//! 批量会话操作的纯逻辑层。
//!
//! 为什么单独成模块：teamserver 只提供单会话的
//! `DELETE /api/v1/agents/{id}`（见 teamserver/src/api/agents/tasking.rs:26-79），
//! 没有批量端点。批量删除必须由前端循环调用单接口，因此这里负责三件容易出错的事：
//! 1. 按模式拼出正确的查询参数（force / deregister_only）；
//! 2. 用有限并发跑完一批，避免 60 多个请求同时打满 teamserver；
//! 3. 把逐条结果汇总成可展示的成功/失败数字，失败项交给界面保留以便重试。
//!
//! 数据来源（证据）：`teamserver/src/api/agents/tasking.rs`
//! - 不带参数：下发 kill 任务，返回 202，等 agent 自己退出；
//! - `?force=true`：下发 kill 后立即从注册表移除；
//! - `?deregister_only=true`：不下发命令，只删服务端记录。

import type { AgentGateway } from "./agentApi.ts";
import { httpStatusMessage, parseHttpError } from "./apiError.ts";

/** 批量处理模式：与 teamserver 的三种 DELETE 语义一一对应。 */
export type BatchDeleteMode = "graceful" | "force" | "deregister";

/** 默认并发数：4 路足够快，又不会把 teamserver 的连接池打满。 */
export const DEFAULT_BATCH_CONCURRENCY = 4;

/** teamserver agent 接口前缀。 */
const AGENTS_PATH = "/api/v1/agents";

/** 单条错误文案最大字符数：弹窗/Toast 只展示一行，避免整段 JSON 撑破布局。 */
const ERROR_MESSAGE_MAX_CHARS = 120;

/** 批量操作的单条结果。 */
export interface BatchDeleteResult {
  /** 调用方传入的会话 id，失败重试时直接复用 */
  agentId: string;
  /** 该条是否成功 */
  ok: boolean;
  /** 失败原因（已转中文）；成功时为 null */
  message: string | null;
}

/** 汇总结果：界面据此选择 Toast 颜色与文案。 */
export interface BatchDeleteSummary {
  /** 去重后的总条数 */
  total: number;
  /** 成功条数 */
  succeeded: number;
  /** 失败条数 */
  failed: number;
  /** 建议的 Toast 语气：全成功=success、部分失败=warn、全失败=error */
  tone: "success" | "warn" | "error";
  /** 失败的会话 id，调用方用它保留选区 */
  failedIds: string[];
}

/** 批量操作进度回调：done 为已完成条数，total 为总条数。 */
export type BatchProgressHandler = (done: number, total: number) => void;

/** 模式对应的中文动作名，用于 Toast 文案。 */
export const BATCH_MODE_ACTION_LABEL: Record<BatchDeleteMode, string> = {
  graceful: "结束会话",
  force: "强制结束",
  deregister: "删除记录",
};

/**
 * 拼出单条会话的删除路径。
 *
 * 参数名必须与服务端完全一致（下划线），否则 serde 会忽略并把请求当成普通结束。
 */
export function batchDeletePath(agentId: string, mode: BatchDeleteMode): string {
  const base = `${AGENTS_PATH}/${encodeURIComponent(agentId)}`;
  if (mode === "force") return `${base}?force=true`;
  if (mode === "deregister") return `${base}?deregister_only=true`;
  return base;
}

/** 把底层异常转成一句可读中文；未知错误保留原文而不是吞掉。 */
export function describeBatchFailure(error: unknown): string {
  const detail = parseHttpError(error);
  if (detail.code === "agent_not_found") {
    return "会话不存在或已经被移除";
  }
  const text = httpStatusMessage(detail.status) ?? detail.message;
  const normalized = text.replace(/\s+/g, " ").trim();
  if (normalized === "") return "未知错误";
  return normalized.length > ERROR_MESSAGE_MAX_CHARS
    ? normalized.slice(0, ERROR_MESSAGE_MAX_CHARS) + "…"
    : normalized;
}

/**
 * 对一批会话执行删除（可注入 gateway，便于单测）。
 *
 * 去重：同一个 id 只请求一次。否则第二条请求会因记录已删而报 404，
 * 把一次成功操作污染成「部分失败」。
 *
 * @param gateway 网络实现
 * @param agentIds 会话 id 列表，允许重复
 * @param mode 处理模式
 * @param concurrency 并发上限；小于 1 时按 1 处理
 * @param onProgress 每完成一条回调一次
 */
export async function batchDeleteAgentsWith(
  gateway: AgentGateway,
  agentIds: readonly string[],
  mode: BatchDeleteMode,
  concurrency: number = DEFAULT_BATCH_CONCURRENCY,
  onProgress?: BatchProgressHandler,
): Promise<BatchDeleteResult[]> {
  // 去重但保持原顺序：结果顺序与传入顺序一致，界面日志更好读。
  const uniqueIds = Array.from(new Set(agentIds));
  const total = uniqueIds.length;
  const results: BatchDeleteResult[] = new Array(total);
  if (total === 0) return results;

  const workerCount = Math.max(1, Math.min(Math.floor(concurrency) || 1, total));
  let nextIndex = 0;
  let done = 0;

  // 固定数量的 worker 从同一个游标取任务，天然实现「最多 N 路并发」。
  const worker = async (): Promise<void> => {
    while (true) {
      const index = nextIndex;
      nextIndex += 1;
      if (index >= total) return;
      const agentId = uniqueIds[index];
      try {
        await gateway.send("DELETE", batchDeletePath(agentId, mode));
        results[index] = { agentId, ok: true, message: null };
      } catch (error) {
        results[index] = { agentId, ok: false, message: describeBatchFailure(error) };
      }
      done += 1;
      onProgress?.(done, total);
    }
  };

  await Promise.all(Array.from({ length: workerCount }, () => worker()));
  return results;
}

/** 生产环境封装：使用默认 gateway 对一批会话执行删除。 */
export function batchDeleteAgents(
  agentIds: readonly string[],
  mode: BatchDeleteMode,
  onProgress?: BatchProgressHandler,
): Promise<BatchDeleteResult[]> {
  // 动态导入：单测只调用 With 版本，不触发 Tauri 依赖链。
  return import("./agentApi.ts").then(({ defaultAgentGateway }) =>
    batchDeleteAgentsWith(
      defaultAgentGateway,
      agentIds,
      mode,
      DEFAULT_BATCH_CONCURRENCY,
      onProgress,
    ),
  );
}

/** 汇总逐条结果；空批次按成功处理，避免界面弹红色错误。 */
export function summarizeBatchResults(results: readonly BatchDeleteResult[]): BatchDeleteSummary {
  const total = results.length;
  const failedIds = results.filter((item) => !item.ok).map((item) => item.agentId);
  const failed = failedIds.length;
  const succeeded = total - failed;
  let tone: BatchDeleteSummary["tone"] = "success";
  if (total > 0 && succeeded === 0) {
    tone = "error";
  } else if (failed > 0) {
    tone = "warn";
  }
  return { total, succeeded, failed, tone, failedIds };
}

/** 生成 Toast 文案：成功、部分失败、全失败三种口径必须能一眼区分。 */
export function batchResultMessage(
  mode: BatchDeleteMode,
  summary: BatchDeleteSummary,
): string {
  const action = BATCH_MODE_ACTION_LABEL[mode];
  if (summary.total === 0) return "没有需要处理的会话";
  if (summary.failed === 0) return `${action}完成：${summary.succeeded} 个会话已处理`;
  if (summary.succeeded === 0) return `${action}失败：${summary.failed} 个会话均未处理`;
  return `${action}部分完成：成功 ${summary.succeeded} 个，失败 ${summary.failed} 个`;
}
