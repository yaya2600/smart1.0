//! 四类 Agent 的「卸载」前端封装。
//!
//! 为什么不能只有一条命令：四个家族的实现不同，界面必须按服务端返回的
//! `AgentType` 精确分派，不能靠进程名猜（Archon 注入 notepad 时进程名是
//! notepad.exe，猜错会把 Demon 的卸载方式套到 Archon 上）。
//!
//! - Specter / Phantom / Archon：下发 `CommandID=3010`（`CommandUninstall`），
//!   由 Agent 自己清持久化、删自身 exe、回包后退出。载荷 8 字节小端：
//!   `[flags: u32][delay_seconds: u32]`；flags 位：1=清持久化、2=删自身、
//!   4=回包后退出；delay 上限 60 秒。
//! - Demon：源码冻结，没有 3010，也不能自删除。卸载 = 下发 `CommandExit`(92)
//!   让注入线程退出，确认 Agent 已停止回调后移除 teamserver 记录；宿主 exe
//!   （例如 notepad.exe）原样保留。
//!
//! 离线/休眠会话收不到任务，界面必须禁用：teamserver 不检查 `active`，
//! 任务会一直排在队列里，等 Agent 下次回连才可能执行。
import type { AgentKind, SessionRecord, SessionStatus } from "./sessionTypes.ts";
import type { AgentGateway } from "./agentApi.ts";
import { defaultAgentGateway, sendAgentTaskWith } from "./agentApi.ts";
import type { AgentTaskQueued, AgentTaskRequest } from "./agentTypes.ts";
import { parseHttpError } from "./apiError.ts";

/** 卸载命令 id：`DemonCommand::CommandUninstall` = 3010。 */
export const UNINSTALL_COMMAND_ID = "3010";

/** 位 0：清理持久化落地点。 */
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

/** 自删除延迟上限，单位秒；与三个 Agent 侧实现保持一致。 */
export const MAX_UNINSTALL_DELAY_SECONDS = 60;

/** 载荷字节数：两个 u32，共 8 字节。 */
const UNINSTALL_PAYLOAD_BYTES = 8;

/** 单个 u32 的字节数；用于计算第二个字段的写入偏移。 */
const U32_BYTES = 4;

/** teamserver agent 接口前缀。 */
const AGENTS_PATH = "/api/v1/agents";

/** Demon 退出确认的默认等待时长，单位毫秒。 */
export const DEMON_EXIT_TIMEOUT_MS = 10_000;

/** Demon 退出确认的默认轮询间隔，单位毫秒。 */
export const DEMON_EXIT_POLL_INTERVAL_MS = 500;

/** 界面上的两种卸载强度；只对 Specter / Phantom 有意义。 */
export type UninstallMode = "persistence" | "full";

/** 三个支持 3010 的家族；Demon 走「结束 + 移除记录」。 */
export type UninstallStrategy = "task" | "demon-exit";

/** 一条待卸载会话的最小信息；批量操作只依赖这三个字段。 */
export interface UninstallTarget {
  /** 8 位十六进制会话 id */
  id: string;
  /** Agent 家族 */
  agent: AgentKind;
  /** 会话状态；只有 active 能收到任务 */
  status: SessionStatus;
}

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

/** Demon 退出等待的可调参数；单测注入 0 延迟，避免真实等待。 */
export interface DemonUninstallOptions {
  /** 最长等待毫秒数 */
  timeoutMs?: number;
  /** 轮询间隔毫秒数 */
  pollIntervalMs?: number;
  /** 等待实现，默认 setTimeout */
  sleep?: (ms: number) => Promise<void>;
}

/** 批量卸载的单条结果。 */
export interface BatchUninstallResult {
  /** 调用方传入的会话 id，失败重试时直接复用 */
  agentId: string;
  /** 是否成功完成卸载动作 */
  ok: boolean;
  /** 失败原因（已转成中文）；成功时为 null */
  message: string | null;
}

/** 批量卸载汇总。 */
export interface BatchUninstallSummary {
  /** 实际处理的条数（不含跳过的会话） */
  total: number;
  /** 成功条数 */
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

/** 默认等待实现：把 setTimeout 包成 Promise。 */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 返回该家族使用的卸载策略。 */
export function uninstallStrategyFor(agent: AgentKind): UninstallStrategy {
  return agent === "Demon" ? "demon-exit" : "task";
}

/**
 * 返回该家族在界面上可选的卸载模式。
 *
 * - Specter / Phantom：持久化清理与完整卸载都支持；
 * - Archon：没有内置持久化，只保留完整卸载；
 * - Demon：没有 3010，模式不适用，返回空数组，界面只显示确认框。
 */
export function uninstallModesFor(agent: AgentKind): readonly UninstallMode[] {
  if (agent === "Demon") return [];
  if (agent === "Archon") return ["full"];
  return ["persistence", "full"];
}

/**
 * 判断会话是否支持卸载。
 *
 * 四类家族都支持，唯一的门槛是「在线」：休眠会话收不到任务，
 * 下发只会得到一条永远不消费的队列记录。
 */
export function canUninstallSession(
  row: Pick<SessionRecord, "agent" | "status">,
): boolean {
  return row.status === "active";
}

/** 不可卸载时的原因文案，直接用作按钮 title。 */
export function uninstallUnavailableReason(
  row: Pick<SessionRecord, "agent" | "status">,
): string | null {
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

/** 下发 3010 卸载命令（可注入 gateway，便于单测）。 */
export function uninstallAgentWith(
  gateway: AgentGateway,
  agentId: string,
  flags: number = DEFAULT_UNINSTALL_FLAGS,
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
): Promise<AgentTaskQueued> {
  return sendAgentTaskWith(gateway, agentId, buildUninstallTask(agentId, flags, delaySeconds));
}

/**
 * Demon 卸载：优雅结束 + 确认退出后移除服务端记录。
 *
 * 为什么不直接 `?force=true`：force 会在入队 CommandExit 后立刻删除注册表，
 * 而队列挂在注册表条目上，条目一删任务就丢了，Agent 下次回连会重新注册。
 * 因此这里先发优雅结束（202），轮询 `Active` 变为 false 后再 deregister。
 *
 * 等待超时不算成功：Agent 可能在长睡眠，操作员可以稍后重试；
 * 与会话记录一起保留，避免界面谎报「已卸载」。
 */
export async function uninstallDemonWith(
  gateway: AgentGateway,
  agentId: string,
  options: DemonUninstallOptions = {},
): Promise<void> {
  const path = `${AGENTS_PATH}/${encodeURIComponent(agentId)}`;
  // 202 = CommandExit(92) 已入队；Agent 在下一次回连时消费。
  await gateway.send("DELETE", path);

  const exited = await waitForDemonExit(gateway, path, options);
  if (!exited) {
    const seconds = Math.round(
      (options.timeoutMs ?? DEMON_EXIT_TIMEOUT_MS) / 1000,
    );
    throw new Error(
      `结束命令已下发，但 Agent 未在 ${seconds} 秒内回连退出；会话记录已保留，可稍后重试`,
    );
  }

  try {
    await gateway.send("DELETE", `${path}?deregister_only=true`);
  } catch (error) {
    // 404：Agent 退出时记录已被别处移除，对卸载而言等同于成功。
    if (parseHttpError(error).status !== 404) throw error;
  }
}

/**
 * 轮询单个 Agent 是否已停止回调。
 *
 * @returns true=已休眠或记录已消失；false=超时仍在回调
 */
async function waitForDemonExit(
  gateway: AgentGateway,
  path: string,
  options: DemonUninstallOptions,
): Promise<boolean> {
  const timeoutMs = Math.max(0, options.timeoutMs ?? DEMON_EXIT_TIMEOUT_MS);
  const pollIntervalMs = Math.max(1, options.pollIntervalMs ?? DEMON_EXIT_POLL_INTERVAL_MS);
  const sleep = options.sleep ?? defaultSleep;
  const deadline = Date.now() + timeoutMs;

  for (;;) {
    try {
      const text = await gateway.send("GET", path);
      const record = JSON.parse(text) as { Active?: boolean };
      if (record.Active === false) return true;
    } catch (error) {
      // 记录已经被移除：没有进程会再回连，视为退出完成。
      if (parseHttpError(error).status === 404) return true;
      // 其他错误（网络抖动、代理重启）继续重试，直到超时。
    }
    if (Date.now() >= deadline) return false;
    await sleep(pollIntervalMs);
  }
}

/**
 * 按家族分派一次卸载。
 *
 * 模式只影响 Specter / Phantom 的 3010 flags；Archon 固定完整卸载
 * （它没有内置持久化），Demon 固定「结束 + 移除记录」。
 */
export async function uninstallTargetWith(
  gateway: AgentGateway,
  target: UninstallTarget,
  mode: UninstallMode = "full",
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
  options: DemonUninstallOptions = {},
): Promise<void> {
  if (!canUninstallSession(target)) {
    throw new Error("会话休眠中，等待下次回连后再卸载");
  }
  if (target.agent === "Demon") {
    await uninstallDemonWith(gateway, target.id, options);
    return;
  }
  const flags =
    target.agent === "Archon" ? DEFAULT_UNINSTALL_FLAGS : UNINSTALL_MODE_FLAGS[mode];
  await uninstallAgentWith(gateway, target.id, flags, delaySeconds);
}

/** 生产环境封装：卸载单条会话（按家族自动分派）。 */
export function uninstallSession(
  row: Pick<SessionRecord, "id" | "agent" | "status">,
  mode: UninstallMode = "full",
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
): Promise<void> {
  return uninstallTargetWith(
    defaultAgentGateway,
    { id: row.id, agent: row.agent, status: row.status },
    mode,
    delaySeconds,
  );
}

/**
 * 生产环境封装：批量卸载。
 *
 * 这里直接复用默认 gateway；单测只调用 `batchUninstallAgentsWith`，
 * 不会触达 Tauri 的 invoke 链路。
 */
export function batchUninstallAgents(
  targets: readonly UninstallTarget[],
  mode: UninstallMode = "full",
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
  onProgress?: BatchUninstallProgressHandler,
): Promise<BatchUninstallResult[]> {
  return batchUninstallAgentsWith(
    defaultAgentGateway,
    targets,
    mode,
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
 * 对一批会话执行卸载。
 *
 * 去重且保持原顺序；worker 池把并发限制在 `concurrency` 以内。
 * 单条失败不会中断整批，结果按输入顺序返回，方便界面只保留失败项。
 */
export async function batchUninstallAgentsWith(
  gateway: AgentGateway,
  targets: readonly UninstallTarget[],
  mode: UninstallMode = "full",
  delaySeconds: number = DEFAULT_UNINSTALL_DELAY_SECONDS,
  concurrency: number = DEFAULT_UNINSTALL_BATCH_CONCURRENCY,
  onProgress?: BatchUninstallProgressHandler,
  options: DemonUninstallOptions = {},
): Promise<BatchUninstallResult[]> {
  // 按 id 去重但保留第一次出现的家族信息。
  const seen = new Set<string>();
  const uniqueTargets: UninstallTarget[] = [];
  for (const target of targets) {
    if (seen.has(target.id)) continue;
    seen.add(target.id);
    uniqueTargets.push(target);
  }

  const total = uniqueTargets.length;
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
      const target = uniqueTargets[index]!;
      try {
        await uninstallTargetWith(gateway, target, mode, delaySeconds, options);
        results[index] = { agentId: target.id, ok: true, message: null };
      } catch (error) {
        results[index] = {
          agentId: target.id,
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
  const skipped = skippedCount > 0 ? `，已跳过 ${skippedCount} 个休眠会话` : "";
  if (summary.total === 0) return `没有可卸载的在线会话${skipped}`;
  if (summary.failed === 0) {
    return `卸载完成：${summary.succeeded} 个会话${skipped}`;
  }
  if (summary.succeeded === 0) {
    return `卸载失败：${summary.failed} 个会话均未完成${skipped}`;
  }
  return `卸载部分完成：成功 ${summary.succeeded} 个，失败 ${summary.failed} 个${skipped}`;
}
