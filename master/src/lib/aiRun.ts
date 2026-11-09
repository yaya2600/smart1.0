// AI 对话面板的接口封装与纯函数。
//
// 数据源是 teamserver 的 `/api/v1/ai/*`：
// master 只发指令、渲染事件、在危险动作上点确认，不自己执行任何东西。
//
// 为什么用轮询而不是 SSE：Tauri 侧只有 `api_get` 这种「取完整响应」的
// 桥接命令，没有流式读取；run 事件存在服务端内存里，按 `after=seq` 增量
// 拉取同样能拿到完整序列，代价是 0.5-1 秒的延迟。
import { apiGetJson, apiSendJson } from "./apiClient.ts";
import { parseHttpError } from "./apiError.ts";

import type {
  AiProvider,
  AiStatus,
  AiToolCall,
  ChatRunState,
  PendingView,
  RunEvent,
  RunSnapshot,
  RunStatus,
} from "./aiRunTypes.ts";

/** 轮询间隔（毫秒）：模型流式输出时足够顺滑，也不会把 teamserver 打满。 */
export const POLL_INTERVAL_MS = 700;

/**
 * 规范化服务端返回的会话 ID。
 *
 * 2026-10-28 之前构建的 teamserver（`2849d5c` 之前）不返回 `session_id`，
 * 直接调用 `.trim()` 会让 master 在 run 已经启动后抛 TypeError，表现为
 * AI 对话显示「失败」并提示重试。这里把缺失/非字符串统一收敛成 null，
 * 由调用方决定是否沿用本地 ID。
 */
export function normalizeServerSessionId(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/** 初始状态：尚无事件。 */
export const EMPTY_RUN_STATE: ChatRunState = {
  status: "running",
  text: "",
  output: "",
  error: null,
  pending: null,
  tools: [],
  lastSeq: 0,
  // 首屏没有发生过事件窗口过期，提示为空。
  resyncNotice: null,
};

/**
 * 读取 AI 可用性。
 *
 * 兼容两种服务端形态：
 * - 新版多供应商目录：直接带 providers / default_provider；
 * - 旧版单供应商：只有 available 与 model。
 * 旧版会被折叠成一个合成供应商，界面因此仍能显示模型下拉框。
 */
export async function getAiStatus(): Promise<AiStatus> {
  const raw = await apiGetJson<Partial<AiStatus> & { model?: string }>("/api/v1/ai/status");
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

/** 启动一次 run；返回初始快照。 */
export async function startAiRun(
  instruction: string,
  sessionId?: string,
  provider?: string,
  model?: string,
): Promise<RunSnapshot> {
  return apiSendJson<RunSnapshot>("POST", "/api/v1/ai/runs", {
    instruction,
    session_id: sessionId ?? null,
    provider: provider ?? null,
    model: model ?? null,
  });
}

/**
 * 解析当前应该显示的供应商。
 *
 * 优先使用会话里保存的选择；供应商被 profile 删除后回落到默认供应商，
 * 再回落到目录第一项。返回 null 表示服务端没有配置任何供应商。
 */
export function resolveProvider(
  status: AiStatus | null,
  requestedId: string | null,
): AiProvider | null {
  // 防御旧服务端/半初始化状态：providers 可能不存在，不能直接读 length。
  const providers = status?.providers ?? [];
  if (providers.length === 0) return null;
  if (requestedId) {
    const requested = providers.find((provider) => provider.id === requestedId);
    if (requested !== undefined) return requested;
  }
  if (status?.default_provider) {
    const fallback = providers.find(
      (provider) => provider.id === status.default_provider,
    );
    if (fallback !== undefined) return fallback;
  }
  return providers[0] ?? null;
}

/**
 * 解析当前供应商下应该显示的模型。
 *
 * 会话保存的模型可能因 profile 调整而消失，因此同样做回退：
 * 指定模型 → 供应商默认模型 → 模型列表第一项。
 */
export function resolveModel(provider: AiProvider | null, requestedModel: string | null): string | null {
  if (provider === null) return null;
  if (requestedModel && provider.models.includes(requestedModel)) return requestedModel;
  if (provider.models.includes(provider.default_model)) return provider.default_model;
  return provider.models[0] ?? null;
}

/**
 * 判断错误是否表示“服务端已经没有这个 run”。
 *
 * teamserver 重启后内存里的 run 会消失，旧版服务端甚至没有 /api/v1/ai 路由。
 * 这类 404 必须把本地轮次收敛为失败；其它错误（断网、超时）仍应继续重试。
 */
export function isRunGoneError(error: unknown): boolean {
  return parseHttpError(error).status === 404;
}

/** 读取快照；after 为已应用的最大 seq。 */
export async function getAiRun(runId: string, after?: number): Promise<RunSnapshot> {
  const suffix = after && after > 0 ? `?after=${after}` : "";
  return apiGetJson<RunSnapshot>(`/api/v1/ai/runs/${encodeURIComponent(runId)}${suffix}`);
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
  return apiSendJson<RunSnapshot>("POST", `/api/v1/ai/runs/${encodeURIComponent(runId)}/confirm`, {
    token,
    scope,
  });
}

/**
 * 拒绝一次 run 的待审批批次。
 *
 * 服务端会把整批动作标记为未执行，run 以 `confirm_denied` 收尾；
 * 与 `cancel` 的区别只体现在审计语义，界面按钮拆开是为了让操作员
 * 明确表达「这批我不批」而不是「任务停掉」。
 */
export async function denyAiRun(runId: string): Promise<RunSnapshot> {
  return apiSendJson<RunSnapshot>("POST", `/api/v1/ai/runs/${encodeURIComponent(runId)}/deny`);
}

/** 取消一次 run。 */
export async function cancelAiRun(runId: string): Promise<RunSnapshot> {
  return apiSendJson<RunSnapshot>("POST", `/api/v1/ai/runs/${encodeURIComponent(runId)}/cancel`);
}

/**
 * 从挂起的 run 恢复：服务端会新建一次 run，沿用旧会话与指令。
 * 旧 run 里未回填的工具调用不会被重放。
 */
export async function resumeAiRun(runId: string): Promise<RunSnapshot> {
  return apiSendJson<RunSnapshot>(
    "POST",
    `/api/v1/ai/runs/${encodeURIComponent(runId)}/resume`,
  );
}

/**
 * 列出需要人工处置的工具调用（状态 unknown/pending/running/abandoned）。
 * 崩溃恢复后先调用它，再决定重试或放弃。
 */
export async function listAiToolCalls(runId: string): Promise<AiToolCall[]> {
  const payload = await apiGetJson<{ calls: AiToolCall[] }>(
    `/api/v1/ai/runs/${encodeURIComponent(runId)}/tool-calls`,
  );
  return payload.calls ?? [];
}

/** 人工处置一条未知调用：retry 允许重试，abandon 放弃。 */
export async function resolveAiToolCall(
  runId: string,
  callId: string,
  action: "retry" | "abandon",
): Promise<AiToolCall[]> {
  const payload = await apiSendJson<{ calls: AiToolCall[] }>(
    "POST",
    `/api/v1/ai/runs/${encodeURIComponent(runId)}/tool-calls/${encodeURIComponent(callId)}`,
    { action },
  );
  return payload.calls ?? [];
}

export function isTerminal(status: RunStatus): boolean {
  // `completed` 是新版服务端的正常终态；旧版仍用 `done`，两者都要收敛。
  return (
    status === "completed" ||
    status === "done" ||
    status === "failed" ||
    status === "cancelled"
  );
}

/** 状态 → 中文文案。 */
export function statusLabel(status: RunStatus): string {
  switch (status) {
    case "queued":
      return "排队中";
    case "running":
      return "执行中";
    case "awaiting_approval":
    case "waiting_confirm":
      return "待确认";
    case "suspended":
      return "已挂起";
    case "completed":
    case "done":
      return "已完成";
    case "failed":
      return "失败";
    case "cancelled":
      return "已取消";
    default:
      return status;
  }
}

/** 风险等级 → 中文文案。 */
export function riskLabel(risk: string): string {
  switch (risk) {
    case "read":
      return "只读";
    case "confirm":
      return "需确认";
    case "danger":
    case "critical":
      return "危险";
    default:
      return risk || "未知";
  }
}

/**
 * 把事件序列应用到状态上。
 *
 * 只按 seq 递增应用：重复事件（轮询窗口重叠）直接跳过，乱序事件丢弃，
 * 保证界面不会重复追加同一段文本。
 *
 * @param state 当前状态
 * @param events 服务端返回的事件（可能为空）
 * @param nowMs 当前时间；仅用于把 confirm_request 的相对秒数换算成绝对过期时间
 */
export function applyRunEvents(
  state: ChatRunState,
  events: RunEvent[],
  nowMs: number = Date.now(),
): ChatRunState {
  let next: ChatRunState = { ...state, tools: state.tools.map((tool) => ({ ...tool })) };

  for (const event of events) {
    if (event.seq <= next.lastSeq) continue;
    next.lastSeq = event.seq;

    switch (event.type) {
      case "status":
        next.status = event.status;
        break;
      case "text_delta":
        next.text += event.text;
        break;
      case "tool_call":
        next.tools = [
          ...next.tools,
          { call_id: event.call_id, name: event.name, input: event.input, ok: null },
        ];
        break;
      case "tool_result":
        next.tools = next.tools.map((tool) =>
          tool.call_id === event.call_id
            ? { ...tool, ok: event.ok, content: event.content }
            : tool,
        );
        break;
      case "confirm_request":
        next.status = "waiting_confirm";
        next.pending = {
          // 老服务端没有 items 字段时回落到摘要文本，界面仍能显示一条。
          tool: event.items?.[0]?.tool ?? "",
          summary: event.summary,
          risk: event.risk,
          token: event.token,
          expires_at_secs: Math.floor(nowMs / 1000) + event.expires_in_secs,
          count: event.count || event.items?.length || 1,
          items: event.items ?? [],
          ...(typeof event.operator === "string" ? { operator: event.operator } : {}),
        };
        break;
      case "done":
        next.status = event.status;
        next.output = event.output;
        // 最终文本以 done 为准：流式增量可能因截断少几个字。
        next.text = event.output || next.text;
        next.stop_reason = event.stop_reason ?? null;
        next.pending = null;
        break;
      case "error":
        next.status = "failed";
        next.error = event.message || event.code || "未知错误";
        next.pending = null;
        break;
      case "resync":
        // 快照是权威状态：事件过期后不再尝试逐条重放，直接整体覆盖。
        next = applySnapshot(next, event.snapshot);
        // 留痕提示：操作员需要知道中间可能有事件没看到。
        next.resyncNotice = "事件窗口已过期，已改用服务端快照同步；中间可能有事件未显示。";
        break;
      default:
        break;
    }
  }

  return next;
}

/**
 * 用快照覆盖状态。
 *
 * 快照比事件更权威：它包含服务端当前的 status / pending / output，
 * 轮询时先应用增量事件，再用快照字段校正，避免漏事件导致界面卡在旧状态。
 */
export function applySnapshot(state: ChatRunState, snapshot: RunSnapshot): ChatRunState {
  const withEvents = applyRunEvents(state, snapshot.events);
  return {
    ...withEvents,
    status: snapshot.status,
    // 停止原因以快照为准；老服务端缺省时保留事件里的值。
    stop_reason: snapshot.stop_reason ?? withEvents.stop_reason ?? null,
    pending: snapshot.pending,
    output: snapshot.output || withEvents.output,
    error: snapshot.error,
    // 快照里的最终文本同样覆盖流式文本，保持两端一致。
    text: snapshot.output ? snapshot.output : withEvents.text,
  };
}

/** 确认弹窗的倒计时文案；已过期返回「已过期」。 */
export function formatCountdown(expiresAtSecs: number, nowSecs: number): string {
  // 非有限值无法计算剩余时间，按已过期处理，避免界面出现 NaN。
  if (!Number.isFinite(expiresAtSecs) || !Number.isFinite(nowSecs)) return "已过期";
  const remaining = Math.floor(expiresAtSecs) - Math.floor(nowSecs);
  if (remaining <= 0) return "已过期";
  return `剩余 ${remaining} 秒`;
}

/**
 * 工具调用的一行摘要：命令类工具展示命令前 80 字，其余展示 key=value。
 *
 * 只是给人看的提示，不参与任何判断；真正的执行参数在 tool_call 事件里。
 */
export function summarizeToolInput(name: string, input: unknown): string {
  if (input === null || typeof input !== "object") {
    return JSON.stringify(input ?? null) ?? "null";
  }
  const record = input as Record<string, unknown>;
  const command = record.command ?? record.instruction;
  if (typeof command === "string" && command.trim()) {
    const text = command.trim().replace(/\s+/g, " ");
    return text.length > 80 ? `${text.slice(0, 80)}…` : text;
  }
  const parts: string[] = [];
  for (const [key, value] of Object.entries(record)) {
    if (value === null || value === undefined) continue;
    if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
      parts.push(`${key}=${String(value)}`);
    }
  }
  const text = parts.join(" ");
  if (!text) return name;
  return text.length > 80 ? `${text.slice(0, 80)}…` : text;
}

/** 从工具结果里取一段可读文本，用于折叠卡片展开区。 */
export function toolResultText(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    const texts = content
      .map((item) => {
        if (item && typeof item === "object" && "text" in item) {
          const text = (item as { text?: unknown }).text;
          return typeof text === "string" ? text : "";
        }
        return "";
      })
      .filter(Boolean);
    if (texts.length > 0) return texts.join("\n");
  }
  try {
    return JSON.stringify(content, null, 2) ?? "";
  } catch {
    return "";
  }
}

/** 待确认视图的安全读取：expires_at_secs 缺失时回落到 0（立即过期）。 */
export function pendingOf(state: ChatRunState): PendingView | null {
  return state.pending;
}

