//! AI run 的事件归并与展示文案：纯函数层，不依赖 Tauri、不依赖时钟。
//!
//! ## 事件模型
//! 事件是串行增量，前端只做「按 seq 去重 + 顺序应用」，不推断模型意图。
//! 最终文本以 done 事件或快照里的 output 为准，避免流式增量丢字。
//!
//! ## 不变量
//! - `lastSeq` 单调递增；任何 `seq <= lastSeq` 的事件都被视为重复或乱序并丢弃。
//! - 终态（completed / done / failed / cancelled）一旦写入，事件桥不再追加文本。
//! - `pending` 只在 confirm_request 出现时建立，在 done / error / 快照里被清空。
//! - 工具轨迹按 `call_id` 配对；先到的 tool_call 建立占位，tool_result 回填结果。
//! - `text` 是可展示的流式文本，`output` 是服务端认定的最终文本，两者分开保存。
//!
//! ## 错误处理
//! 本模块不抛异常：未知事件类型直接跳过，未知状态原样显示，工具结果解析失败
//! 返回空串。这样单条脏数据不会拖垮整个会话视图。

import type { ChatRunState, PendingView, RunEvent, RunSnapshot, RunStatus } from "../aiRunTypes.ts";

/** 工具摘要的最大字符数；超出后截断并加省略号，保证一行能放下。 */
const SUMMARY_MAX_CHARS = 80;

/** 事件窗口过期后的固定提示；保留在状态里让操作员知道中间可能缺事件。 */
export const RESYNC_NOTICE = "事件窗口已过期，已改用服务端快照同步；中间可能有事件未显示。";

/** 初始状态：尚无事件。 */
export const EMPTY_RUN_STATE: ChatRunState = {
  // 新建轮次默认处于执行中，等待首个 status 事件校正。
  status: "running",
  // 流式文本与最终文本初始都为空。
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
 * 判断状态是否仍然占用运行时。
 *
 * 只有后端确实还在推进的状态才算「活跃」：排队、执行、待确认。
 * `suspended` 专门排除在外 —— 它是进程重启后的中断态，后端已经不再跑，
 * 用户既可以点「恢复执行」新建 run，也可以直接发下一条指令。
 * 发送按钮、停止按钮、删除会话都按这个口径判断，不能直接拿 `!isTerminal`
 * 顶替，否则一条挂起的旧轮次会把整个会话永久锁住。
 */
export function isLiveStatus(status: RunStatus): boolean {
  return (
    status === "queued" ||
    status === "running" ||
    status === "awaiting_approval" ||
    status === "waiting_confirm"
  );
}

/**
 * 判断状态是否已经结束。
 *
 * 终态不再接收增量事件；`completed` 是新版服务端的正常终态，旧版仍用
 * `done`，两者都要收敛，否则历史会话会被误判为仍在执行。
 */
export function isTerminal(status: RunStatus): boolean {
  return status === "completed" || status === "done" || status === "failed" || status === "cancelled";
}

/**
 * 状态 → 中文文案。
 *
 * 状态胶囊直接展示返回值，因此每个服务端枚举都必须有对应中文；未知状态
 * 原样显示，便于在界面上发现服务端新增了未适配的取值。
 */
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

/**
 * 风险等级 → 中文文案。
 *
 * `danger` 与 `critical` 在旧数据里都表示高危，统一显示「危险」；
 * 空字符串回落到「未知」，避免确认弹窗出现空白标签。
 */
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
 * 只按 seq 递增应用：重复事件直接跳过，乱序事件丢弃，保证界面不会重复
 * 追加同一段文本。工具轨迹先浅拷贝再改写，避免污染调用方持有的旧状态。
 *
 * 各事件分支的副作用：
 * - status：只改状态，不清空已有文本。
 * - text_delta：追加流式文本。
 * - tool_call / tool_result：维护工具轨迹，未配对的结果先占位。
 * - confirm_request：进入待确认态，并把相对秒数换成绝对过期时间。
 * - done：写入最终文本、停止原因，并清空待确认项。
 * - error：进入失败终态，保留可读错误信息。
 * - resync：整份快照覆盖，随后打上过期提示。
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
    // 去重与防乱序都在这一行完成：事件只允许严格递增。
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
        // 结果尚未返回，ok 先置 null，由后续 tool_result 回填。
        next.tools = [
          ...next.tools,
          { call_id: event.call_id, name: event.name, input: event.input, ok: null },
        ];
        break;
      case "tool_result":
        next.tools = next.tools.map((tool) =>
          tool.call_id === event.call_id ? { ...tool, ok: event.ok, content: event.content } : tool,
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
          // 相对秒数在这里一次性换算成绝对秒，弹窗倒计时不再依赖事件到达时刻。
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
        // message 更适合展示；缺失时退回错误码，再退回通用文案。
        next.error = event.message || event.code || "未知错误";
        next.pending = null;
        break;
      case "resync":
        // 快照是权威状态：事件过期后不再逐条重放，直接整体覆盖。
        next = applySnapshot(next, event.snapshot);
        next.resyncNotice = RESYNC_NOTICE;
        break;
      default:
        // 未知事件类型来自更新版服务端；跳过而不是报错，保证前后端可独立升级。
        break;
    }
  }

  return next;
}

/**
 * 用快照覆盖状态。
 *
 * 快照比事件更权威：它包含当前 status / pending / output。事件桥收到动作
 * 返回的快照或事件缺口时，都先合并增量再用快照字段校正，避免漏事件导致
 * 界面卡在旧状态。
 *
 * 注意合并顺序：先 applyRunEvents 消化快照携带的增量，再用快照标量字段
 * 覆盖。这样即使快照里的事件比本地少，标量状态仍然正确。
 */
export function applySnapshot(state: ChatRunState, snapshot: RunSnapshot): ChatRunState {
  const withEvents = applyRunEvents(state, snapshot.events);
  return {
    ...withEvents,
    status: snapshot.status,
    // 停止原因以快照为准；老服务端缺省时保留事件里的值。
    stop_reason: snapshot.stop_reason ?? withEvents.stop_reason ?? null,
    pending: snapshot.pending,
    // 空 output 表示服务端没有产出最终文本，此时保留流式文本。
    output: snapshot.output || withEvents.output,
    error: snapshot.error,
    // 快照里的最终文本同样覆盖流式文本，保持两端一致。
    text: snapshot.output ? snapshot.output : withEvents.text,
  };
}

/**
 * 确认弹窗的倒计时文案。
 *
 * 输入是绝对秒。非有限值无法计算剩余时间，按已过期处理，避免界面出现
 * NaN；剩余不足一秒也显示「已过期」，不给用户「还有 0 秒」的歧义。
 */
export function formatCountdown(expiresAtSecs: number, nowSecs: number): string {
  if (!Number.isFinite(expiresAtSecs) || !Number.isFinite(nowSecs)) return "已过期";
  const remaining = Math.floor(expiresAtSecs) - Math.floor(nowSecs);
  if (remaining <= 0) return "已过期";
  return `剩余 ${remaining} 秒`;
}

/**
 * 工具调用的一行摘要：命令类工具展示命令前 80 字，其余展示 key=value。
 *
 * 只是给人看的提示，不参与任何判断；真正的执行参数在 tool_call 事件里。
 * 取 command 或 instruction 作为主文本，能覆盖执行类与生成类工具；没有
 * 主文本时把标量参数拼成 key=value，跳过对象与数组，保证摘要始终单行。
 */
export function summarizeToolInput(name: string, input: unknown): string {
  if (input === null || typeof input !== "object") {
    return JSON.stringify(input ?? null) ?? "null";
  }
  const record = input as Record<string, unknown>;
  const command = record.command ?? record.instruction;
  if (typeof command === "string" && command.trim()) {
    // 折叠换行与连续空白，避免摘要撑破工具卡片的高度。
    const text = command.trim().replace(/\s+/g, " ");
    return text.length > SUMMARY_MAX_CHARS ? `${text.slice(0, SUMMARY_MAX_CHARS)}…` : text;
  }
  const parts: string[] = [];
  for (const [key, value] of Object.entries(record)) {
    if (value === null || value === undefined) continue;
    if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
      parts.push(`${key}=${String(value)}`);
    }
  }
  const text = parts.join(" ");
  // 没有任何可读参数时退回工具名，卡片标题不至于空着。
  if (!text) return name;
  return text.length > SUMMARY_MAX_CHARS ? `${text.slice(0, SUMMARY_MAX_CHARS)}…` : text;
}

/**
 * 从工具结果里取一段可读文本，用于折叠卡片展开区。
 *
 * 支持三种形态：纯字符串直接返回；内容块数组按 text 字段拼接；其余结构
 * 用缩进 JSON 展示。序列化失败（循环引用等）返回空串，不让界面崩溃。
 */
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

/**
 * 待确认视图的安全读取：缺失时返回 null，由调用方决定是否显示弹窗。
 * 单独包一层是为了让渲染层不直接依赖状态结构，后续换存储格式只需改这里。
 */
export function pendingOf(state: ChatRunState): PendingView | null {
  return state.pending;
}
