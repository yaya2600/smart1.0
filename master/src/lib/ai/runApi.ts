//! AI run 的命令层：所有数据都经 `commands.ts` 的 Tauri 封装进出。
//!
//! 契约：
//! - 启动对话 → 命令 `ai_run`，入参沿用旧 POST body 的键名与 null 语义；
//! - 取消对话 → 命令 `ai_cancel`，入参 `{ runId }`；
//! - 其余动作（状态、取快照、确认、拒绝、恢复、工具调用）→ 命令 `ai_run`，
//!   用顶层 `action` 字段区分。
//!
//! 说明：动作名与参数形状是前端按 v2 单进程架构约定出来的假设，Rust 侧命令
//! 尚未接线时需要同步实现；这里集中在一处，接线后只改本文件。
//!
//! 流式 token 与 run 事件不走本文件，分别由 `ai:token`、`agent:event` 推送。

import { aiCancel, aiRun } from "../commands.ts";

import type { AiStatus, AiToolCall, RunSnapshot } from "../aiRunTypes.ts";

/** `ai_run` 的顶层动作名；与 Rust 侧 `ai_run` 的分支一一对应。 */
const AI_ACTION = {
  /** 读取 AI 可用性与供应商目录。 */
  status: "status",
  /** 按 runId 取快照，可按 after 增量取事件。 */
  get: "get",
  /** 批准一批危险动作。 */
  confirm: "confirm",
  /** 拒绝一批危险动作，run 以确认被拒收尾。 */
  deny: "deny",
  /** 从挂起的 run 恢复成新 run。 */
  resume: "resume",
  /** 列出需要人工处置的工具调用。 */
  toolCalls: "tool_calls",
  /** 人工处置一条工具调用（重试或放弃）。 */
  toolCallResolve: "tool_call_resolve",
} as const;

/** 判断「run 已不存在」的错误特征片段；全部按小写比较。 */
const RUN_GONE_NEEDLES: readonly string[] = [
  // HTTP 桥接层把状态码写进错误文本时最常见的形式。
  "404",
  // Rust 侧自定义错误码的 snake_case 形式。
  "not_found",
  // Rust 侧直接给出的英文说明。
  "run not found",
];

/** 错误对象可能带 message / code 字段，供 describeInvokeError 读取。 */
interface ErrorLike {
  /** 可读错误说明。 */
  message?: unknown;
  /** 机器可读错误码。 */
  code?: unknown;
}

/**
 * 把 invoke 抛出的任意值收敛成一句可读文案。
 *
 * Tauri 的 reject 值可能是字符串、Error 或 `{ code, message }` 对象；
 * 界面只需要一句能显示的话，兜底文案避免出现 "[object Object]"。
 */
export function describeInvokeError(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  if (error !== null && typeof error === "object") {
    const record = error as ErrorLike;
    if (typeof record.message === "string" && record.message) return record.message;
    if (typeof record.code === "string" && record.code) return record.code;
  }
  return "AI 调用失败（未知错误）";
}

/**
 * 判断错误是否表示「服务端已经没有这个 run」。
 *
 * 进程重启后内存里的 run 会消失，这类错误必须把本地轮次收敛为失败；
 * 其它错误（断网、超时）仍应允许重试。
 */
export function isRunGoneError(error: unknown): boolean {
  const text = describeInvokeError(error).toLowerCase();
  return RUN_GONE_NEEDLES.some((needle) => text.includes(needle));
}

/**
 * 读取 AI 可用性。
 *
 * 兼容两种服务端形态：
 * - 新版多供应商目录：直接带 providers / default_provider；
 * - 旧版单供应商：只有 available 与 model。
 * 旧版会被折叠成一个合成供应商，界面因此仍能显示模型下拉框。
 */
export async function getAiStatus(): Promise<AiStatus> {
  const raw = await aiRun<Partial<AiStatus> & { model?: string }>({
    action: AI_ACTION.status,
  });
  const legacyModel = typeof raw.model === "string" ? raw.model.trim() : "";
  const providers =
    Array.isArray(raw.providers) && raw.providers.length > 0
      ? raw.providers
      : legacyModel
        ? [
            {
              id: "default",
              label: "默认供应商",
              kind: "openai",
              models: [legacyModel],
              default_model: legacyModel,
              available: raw.available !== false,
            },
          ]
        : [];
  return {
    available: raw.available === true,
    default_provider: raw.default_provider ?? providers[0]?.id ?? null,
    providers,
    knowledge: raw.knowledge === true,
    auto_distill: raw.auto_distill === true,
  };
}

/**
 * 启动一次 run；返回初始快照。
 *
 * 入参保持旧 POST body 的键名与 null 语义：Rust 侧 `ai_run` 直接反序列化
 * 同一份结构，前端不做 camelCase 转换。
 */
export async function startAiRun(
  instruction: string,
  sessionId?: string,
  provider?: string,
  model?: string,
): Promise<RunSnapshot> {
  // 启动动作不额外加 action 字段：入参严格等于旧 POST body，Rust 侧靠
  // instruction 是否存在来识别。
  return aiRun<RunSnapshot>({
    instruction,
    session_id: sessionId ?? null,
    provider: provider ?? null,
    model: model ?? null,
  });
}

/** 读取快照；after 为已应用的最大 seq，缺省表示取全量。 */
export async function getAiRun(runId: string, after?: number): Promise<RunSnapshot> {
  return aiRun<RunSnapshot>({
    action: AI_ACTION.get,
    runId,
    after: after && after > 0 ? after : null,
  });
}

/**
 * 确认一次危险动作。
 *
 * `scope = "run"` 表示本批次里的动作种类在本次 run 内不再询问；
 * 默认 `once` 只批准当前这一批。
 */
export async function confirmAiRun(
  runId: string,
  token: string,
  scope: "once" | "run" = "once",
): Promise<RunSnapshot> {
  return aiRun<RunSnapshot>({ action: AI_ACTION.confirm, runId, token, scope });
}

/**
 * 拒绝一次 run 的待审批批次。
 *
 * 服务端会把整批动作标记为未执行，run 以确认被拒收尾；与 cancel 的区别
 * 只体现在语义上，界面把两个按钮拆开是为了让操作员表达明确意图。
 */
export async function denyAiRun(runId: string): Promise<RunSnapshot> {
  return aiRun<RunSnapshot>({ action: AI_ACTION.deny, runId });
}

/** 取消一次 run；走专用命令 `ai_cancel`。 */
export async function cancelAiRun(runId: string): Promise<RunSnapshot> {
  return aiCancel<RunSnapshot>(runId);
}

/**
 * 从挂起的 run 恢复：服务端会新建一次 run，沿用旧会话与指令。
 * 旧 run 里未回填的工具调用不会被重放。
 */
export async function resumeAiRun(runId: string): Promise<RunSnapshot> {
  return aiRun<RunSnapshot>({ action: AI_ACTION.resume, runId });
}

/**
 * 列出需要人工处置的工具调用（状态 unknown/pending/running/abandoned）。
 * 崩溃恢复后先调用它，再决定重试或放弃。
 */
export async function listAiToolCalls(runId: string): Promise<AiToolCall[]> {
  const payload = await aiRun<{ calls?: AiToolCall[] }>({
    action: AI_ACTION.toolCalls,
    runId,
  });
  return payload.calls ?? [];
}

/** 人工处置一条未知调用：retry 允许重试，abandon 放弃。 */
export async function resolveAiToolCall(
  runId: string,
  callId: string,
  action: "retry" | "abandon",
): Promise<AiToolCall[]> {
  const payload = await aiRun<{ calls?: AiToolCall[] }>({
    action: AI_ACTION.toolCallResolve,
    runId,
    callId,
    resolution: action,
  });
  return payload.calls ?? [];
}
