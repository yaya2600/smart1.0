//! Specter 卸载命令（3010）的前端封装。
//!
//! 为什么需要单独一条命令：Specter 的持久化有三个落地点（注册表 Run 键、
//! 启动目录脚本、PowerShell profile 标记块），普通「结束会话」只会终止进程，
//! 下次登录仍会被拉起来。3010 让 Agent 自己按顺序清理持久化、安排自删除，
//! 并在回包后退出。
//!
//! 协议来源：agent/specter/src/dispatch/uninstall.rs
//! - CommandID = 3010（`DemonCommand::CommandUninstall`）；
//! - 载荷 8 字节，小端：`[flags: u32][delay_seconds: u32]`；
//! - flags 位：1=清持久化、2=删自身、4=回包后退出；
//! - delay 单位秒，Agent 侧上限 60 秒。
//!
//! 与「结束会话」的边界：结束会话走 DELETE /api/v1/agents/{id}；
//! 卸载走 POST /api/v1/agents/{id}/task，是一条真实下发给 Agent 的任务。
import type { SessionRecord } from "./sessionTypes.ts";
import type { AgentGateway } from "./agentApi.ts";
import { defaultAgentGateway, sendAgentTaskWith } from "./agentApi.ts";
import type { AgentTaskQueued, AgentTaskRequest } from "./agentTypes.ts";

/** 卸载命令 id：`DemonCommand::CommandUninstall` = 3010。 */
export const UNINSTALL_COMMAND_ID = "3010";

/** 位 0：清理三种持久化落地点。 */
export const UNINSTALL_FLAG_REMOVE_PERSISTENCE = 1 << 0;

/** 位 1：删除 Agent 自身 exe。 */
export const UNINSTALL_FLAG_DELETE_SELF = 1 << 1;

/** 位 2：回包后退出进程。 */
export const UNINSTALL_FLAG_EXIT_AFTER = 1 << 2;

/** 默认动作掩码：清持久化 + 删自身 + 回包后退出（与 Agent 侧默认值一致）。 */
export const DEFAULT_UNINSTALL_FLAGS =
  UNINSTALL_FLAG_REMOVE_PERSISTENCE |
  UNINSTALL_FLAG_DELETE_SELF |
  UNINSTALL_FLAG_EXIT_AFTER;

/** 默认自删除延迟，单位秒；给回包留出网络与落库时间。 */
export const DEFAULT_UNINSTALL_DELAY_SECONDS = 3;

/** 自删除延迟上限，单位秒；与 agent/specter/src/dispatch/uninstall.rs 保持一致。 */
export const MAX_UNINSTALL_DELAY_SECONDS = 60;

/** 载荷字节数：两个 u32，共 8 字节。 */
const UNINSTALL_PAYLOAD_BYTES = 8;

/** 单个 u32 的字节数；用于计算第二个字段的写入偏移。 */
const U32_BYTES = 4;

/** 界面上的两种卸载强度。 */
export type UninstallMode = "persistence" | "full";

/** 模式对应的动作掩码；只有这两种是产品语义，避免界面拼出半套组合。 */
export const UNINSTALL_MODE_FLAGS: Record<UninstallMode, number> = {
  persistence: UNINSTALL_FLAG_REMOVE_PERSISTENCE,
  full: DEFAULT_UNINSTALL_FLAGS,
};

/** 模式的中文名，用于按钮与 Toast。 */
export const UNINSTALL_MODE_LABEL: Record<UninstallMode, string> = {
  persistence: "仅清持久化",
  full: "完整卸载",
};

/** 批量卸载的单条结果。 */
export interface BatchUninstallResult {
  /** 调用方传入的会话 id，失败重试时直接复用 */
  agentId: string;
  /** 是否成功把任务交给 teamserver */
  ok: boolean;
  /** 失败原因（已转成中文）；成功时为 null */
  message: string | null;
}

/** 批量卸载汇总。 */
export interface BatchUninstallSummary {
  /** 实际下发的条数（不含跳过的会话） */
  total: number;
  /** 成功入队条数 */
  succeeded: number;
  /** 失败条数 */
  failed: number;
  /** 建议的 Toast 语气：全成功=success、部分失败=warn、全失败=error */
  tone: "success" | "warn" | "error";
  /** 失败的会话 id，界面用它保留选区 */
  failedIds: string[];
}

/** 批量进度回调：done 为已完成条数，total 为总条数。 */
export type BatchUninstallProgressHandler = (done: number, total: number) => void;

/** 默认并发数：与批量结束会话保持一致，避免打满 teamserver 连接池。 */
export const DEFAULT_UNINSTALL_BATCH_CONCURRENCY = 4;

/** 批量错误文案最大字符数：Toast 只展示一行。 */
const ERROR_MESSAGE_MAX_CHARS = 120;

/**
 * 判断会话是否支持卸载。
 *
 * 只有 Specter 实现了 3010；Demon / Archon / Phantom 收到后会返回「不支持」。
 * 离线会话收不到任务，因此也必须排除，否则只会得到一条永远不消费的队列记录。
 */
export function canUninstallSession(
  row: Pick<SessionRecord, "agent" | "status">,
): boolean {
  return row.agent === "Specter" && row.status === "active";
}

/** 不可卸载时的原因文案，直接用作按钮 title。 */
export function uninstallUnavailableReason(
  row: Pick<SessionRecord, "agent" | "status">,
): string | null {
  if (row.agent !== "Specter") return "仅 Specter Agent 支持卸载命令";
  if (row.status !== "active") return "会话休眠中，等待下次回连后再卸载";
  return null;
}

/** 把延迟钳制到协议允许范围：负数按 0、超过 60 按 60、小数向下取整。 */
export function clampUninstallDelay(seconds: number): number {
  if (!Number.isFinite(seconds)) return DEFAULT_UNINSTALL_DELAY_SECONDS;
  return Math.max(0, Math.min(MAX_UNINSTALL_DELAY_SECONDS, Math.trunc(seconds)));
}

/** 把字节数组转成 base64；浏览器与 Node 都提供 btoa。 */
function base64FromBytes(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

/**
 * 构造 3010 的二进制载荷（base64）。
 *
 * 小端写入与 Rust 的 `u32::from_le_bytes` 对齐；字段顺序不能交换，
 * 否则 Agent 会把 flags 当延迟、把延迟当 flags。
 *
 * @param flags 动作位掩码
 * @param delaySeconds 删除自身前的等待秒数
 */
export function buildUninstallPayload(
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
): string {
  const bytes = new Uint8Array(UNINSTALL_PAYLOAD_BYTES);
  const view = new DataView(bytes.buffer);
  // 只保留低 3 位：高位是未来扩展位，当前 Agent 不认识，提前丢弃便于日志比对。
  const normalizedFlags = Math.trunc(flags) & DEFAULT_UNINSTALL_FLAGS;
  view.setUint32(0, normalizedFlags, true);
  view.setUint32(U32_BYTES, clampUninstallDelay(delaySeconds), true);
  return base64FromBytes(bytes);
}

/**
 * 构造 3010 任务请求体。
 *
 * `TaskID` 留空由服务端分配；`CommandLine` 只用于审计日志可读性，
 * Agent 侧只读 `PayloadBase64`。
 */
export function buildUninstallTask(
  agentId: string,
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
): AgentTaskRequest {
  const delay = clampUninstallDelay(delaySeconds);
  return {
    TaskID: "",
    CommandID: UNINSTALL_COMMAND_ID,
    CommandLine: `uninstall agent (flags=${Math.trunc(flags) & DEFAULT_UNINSTALL_FLAGS}, delay=${delay}s)`,
    DemonID: agentId.toUpperCase(),
    PayloadBase64: buildUninstallPayload(flags, delay),
  };
}

/** 下发卸载命令（可注入 gateway，便于单测）。 */
export function uninstallAgentWith(
  gateway: AgentGateway,
  agentId: string,
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
): Promise<AgentTaskQueued> {
  return sendAgentTaskWith(gateway, agentId, buildUninstallTask(agentId, flags, delaySeconds));
}

/** 生产环境封装：向一个 Specter 会话下发卸载命令。 */
export function uninstallAgent(
  agentId: string,
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
): Promise<AgentTaskQueued> {
  return uninstallAgentWith(defaultAgentGateway, agentId, flags, delaySeconds);
}

/**
 * 生产环境封装：批量下发卸载命令。
 *
 * 这里直接复用默认 gateway；单测只调用 `batchUninstallAgentsWith`，
 * 不会触达 Tauri 的 invoke 链路。
 */
export function batchUninstallAgents(
  agentIds: readonly string[],
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
  onProgress?: BatchUninstallProgressHandler,
): Promise<BatchUninstallResult[]> {
  return batchUninstallAgentsWith(
    defaultAgentGateway,
    agentIds,
    flags,
    delaySeconds,
    DEFAULT_UNINSTALL_BATCH_CONCURRENCY,
    onProgress,
  );
}

/** 把底层异常压成一行中文，避免整段 JSON 撑破 Toast。 */
export function describeUninstallFailure(error: unknown): string {
  const text = error instanceof Error ? error.message : String(error);
  const normalized = text.replace(/\s+/g, " ").trim();
  if (normalized === "") return "未知错误";
  return normalized.length > ERROR_MESSAGE_MAX_CHARS
    ? normalized.slice(0, ERROR_MESSAGE_MAX_CHARS) + "…"
    : normalized;
}

/**
 * 对一批会话下发卸载命令。
 *
 * 去重且保持原顺序；worker 池把并发限制在 `concurrency` 以内。
 * 单条失败不会中断整批，结果按输入顺序返回，方便界面只保留失败项。
 */
export async function batchUninstallAgentsWith(
  gateway: AgentGateway,
  agentIds: readonly string[],
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
  concurrency: number = DEFAULT_UNINSTALL_BATCH_CONCURRENCY,
  onProgress?: BatchUninstallProgressHandler,
): Promise<BatchUninstallResult[]> {
  const uniqueIds = Array.from(new Set(agentIds));
  const total = uniqueIds.length;
  const results: BatchUninstallResult[] = new Array(total);
  if (total === 0) return results;

  const workerCount = Math.max(1, Math.min(Math.floor(concurrency) || 1, total));
  let nextIndex = 0;
  let done = 0;

  const worker = async (): Promise<void> => {
    while (true) {
      const index = nextIndex;
      nextIndex += 1;
      if (index >= total) return;
      const agentId = uniqueIds[index]!;
      try {
        await uninstallAgentWith(gateway, agentId, flags, delaySeconds);
        results[index] = { agentId, ok: true, message: null };
      } catch (error) {
        results[index] = {
          agentId,
          ok: false,
          message: describeUninstallFailure(error),
        };
      }
      done += 1;
      onProgress?.(done, total);
    }
  };

  await Promise.all(Array.from({ length: workerCount }, () => worker()));
  return results;
}

/** 汇总逐条结果；空批次按成功处理，避免界面弹红色错误。 */
export function summarizeBatchUninstallResults(
  results: readonly BatchUninstallResult[],
): BatchUninstallSummary {
  const total = results.length;
  const failedIds = results.filter((item) => !item.ok).map((item) => item.agentId);
  const failed = failedIds.length;
  const succeeded = total - failed;
  let tone: BatchUninstallSummary["tone"] = "success";
  if (total > 0 && succeeded === 0) tone = "error";
  else if (failed > 0) tone = "warn";
  return { total, succeeded, failed, tone, failedIds };
}

/** 生成批量 Toast 文案；跳过数量单独说明，避免操作员误以为漏发。 */
export function batchUninstallMessage(
  summary: BatchUninstallSummary,
  skippedCount = 0,
): string {
  const skipped = skippedCount > 0 ? `，已跳过 ${skippedCount} 个不支持的会话` : "";
  if (summary.total === 0) return `没有可卸载的 Specter 在线会话${skipped}`;
  if (summary.failed === 0) {
    return `卸载命令已下发：${summary.succeeded} 个会话${skipped}`;
  }
  if (summary.succeeded === 0) {
    return `卸载命令下发失败：${summary.failed} 个会话均未入队${skipped}`;
  }
  return `卸载部分下发：成功 ${summary.succeeded} 个，失败 ${summary.failed} 个${skipped}`;
}
