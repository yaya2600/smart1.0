// AI 对话面板的数据契约：字段与 teamserver `/api/v1/ai/*` 的 JSON 一一对应。
//
// 事件是串行增量，前端只做「按 seq 去重 + 顺序应用」，不推断模型意图；
// 最终文本以 done 事件里的 output 为准，避免流式增量丢字。

/**
 * run 状态；与 `RunStatus` 的 snake_case 序列化一致。
 *
 * `waiting_confirm` / `done` 是升级前的旧编码，保留它们是为了让本地缓存的
 * 历史快照仍能读回；新服务端分别输出 `awaiting_approval` / `completed`。
 */
export type RunStatus =
  | "queued"
  | "running"
  | "awaiting_approval"
  | "suspended"
  | "completed"
  | "failed"
  | "cancelled"
  | "waiting_confirm"
  | "done";

/**
 * run 的停止原因；老服务端不返回该字段。
 * 状态回答“结果如何”，停止原因回答“为什么停”。
 */
export type StopReason =
  | "completed"
  | "max_turns"
  | "max_tokens"
  | "max_wallclock"
  | "loop_detected"
  | "provider_error"
  | "cancelled"
  | "confirm_denied";

/** 待确认批次里的单项；与 `PendingItemView` 一致。 */
export interface PendingItemView {
  /** 工具名，例如 agent_kill。 */
  tool: string;
  /** 中文摘要，直接展示给操作员。 */
  summary: string;
  /** 操作目标：agent ID、监听器名、文件路径或接口命令名；老服务端可能缺省。 */
  target?: string;
  /** 脱敏并截断后的原始参数，供操作员核对完整命令；老服务端可能缺省。 */
  args?: unknown;
}

/** 危险动作待确认视图；与 `PendingView` 一致。 */
export interface PendingView {
  /** 工具名；批次内工具不一致时为 batch。 */
  tool: string;
  /** 中文摘要，直接展示给操作员。 */
  summary: string;
  /** 风险等级：teamserver 当前返回 `critical`。 */
  risk: string;
  /** 一次性确认令牌。 */
  token: string;
  /** 过期时间（Unix 秒）。 */
  expires_at_secs: number;
  /** 本批次的操作条数。 */
  count: number;
  /** 本批次逐条明细。 */
  items: PendingItemView[];
  /** 发起该 run 的操作员（申请人）；老服务端可能缺省。 */
  operator?: string;
}

/**
 * 需要人工处置的工具调用；崩溃恢复后由 `GET /ai/runs/{id}/tool-calls` 返回。
 *
 * `unknown` 表示“可能已执行但没回填”，重试前必须由操作员判断副作用。
 */
export interface AiToolCall {
  /** 模型给出的调用 ID。 */
  call_id: string;
  /** 工具名。 */
  tool: string;
  /** pending / running / unknown / abandoned。 */
  status: string;
  /** 占位时间（Unix 毫秒）。 */
  started_at_ms: number;
  /** 完成时间；未回填为 null。 */
  finished_at_ms: number | null;
}

/** 一条 run 事件；`type` 是 serde 的 tag 字段。 */
export type RunEvent =
  | { seq: number; type: "status"; status: RunStatus }
  | { seq: number; type: "text_delta"; text: string }
  | { seq: number; type: "tool_call"; call_id: string; name: string; input: unknown }
  | {
      seq: number;
      type: "tool_result";
      call_id: string;
      name: string;
      ok: boolean;
      content: unknown;
    }
  | {
      seq: number;
      type: "confirm_request";
      token: string;
      summary: string;
      risk: string;
      expires_in_secs: number;
      /** 本批次的操作条数。 */
      count: number;
      /** 本批次逐条明细。 */
      items: PendingItemView[];
      /** 发起该 run 的操作员（申请人）。 */
      operator?: string;
    }
  | {
      seq: number;
      type: "done";
      status: RunStatus;
      output: string;
      /** 停止原因；老服务端可能缺省。 */
      stop_reason?: StopReason | null;
    }
  | { seq: number; type: "error"; code: string; message: string }
  /** 操作员从历史 run 恢复；新 run 继承旧会话与指令。老服务端不会发。 */
  | {
      seq: number;
      type: "resumed";
      from_run_id: string;
      operator: string;
    }
  /**
   * 事件已过期或补拉失败；服务端附带完整快照，客户端必须用快照覆盖状态。
   * `seq` 使用快照最后一条事件的序号，便于去重逻辑继续前进。
   */
  | {
      seq: number;
      type: "resync";
      reason: string;
      snapshot: RunSnapshot;
    };

/** 一次 run 的快照；`GET /api/v1/ai/runs/{id}` 的响应。 */
export interface RunSnapshot {
  /** run ID。 */
  run_id: string;
  /** 发起操作员。 */
  operator: string;
  /** 会话 ID；服务端生成或沿用客户端传入的 ID。 */
  session_id?: string;
  /** 原始指令。 */
  instruction: string;
  /** 实际使用的供应商 ID（profile 里的 `Providers[].Id`）。 */
  provider: string;
  /** 实际使用的模型名。 */
  model: string;
  /** 当前状态。 */
  status: RunStatus;
  /** 创建时间（Unix 毫秒）。 */
  created_at_ms: number;
  /** 最近更新时间（Unix 毫秒）。 */
  updated_at_ms: number;
  /** 最终文本。 */
  output: string;
  /** 失败原因。 */
  error: string | null;
  /** 停止原因；运行中为 null，老服务端可能缺省。 */
  stop_reason?: StopReason | null;
  /** 待确认动作。 */
  pending: PendingView | null;
  /**
   * 当前事件环中仍可回放的最小序号；0 表示从未淘汰过事件。
   * 客户端游标小于它时，下一次连接会收到 `resync` 快照。
   */
  events_min_seq?: number;
  /** 本次返回的事件（按 after 过滤）。 */
  events: RunEvent[];
}

/** `/api/v1/ai/status` 里的单个供应商。 */
export interface AiProvider {
  /** 供应商稳定 ID，启动 run 时原样回传。 */
  id: string;
  /** 界面显示名。 */
  label: string;
  /** 协议类型：openai 或 anthropic。 */
  kind: string;
  /** 该供应商允许选择的模型。 */
  models: string[];
  /** 未显式指定模型时使用的默认模型。 */
  default_model: string;
  /** 服务端是否读到了该供应商的 API key。 */
  available: boolean;
}

/** AI 可用性与供应商目录；`GET /api/v1/ai/status` 的响应。 */
export interface AiStatus {
  /** 至少一个供应商可用时为 true。 */
  available: boolean;
  /** 未指定供应商时使用的 ID；未配置时为 null。 */
  default_provider: string | null;
  /** profile 里的供应商目录。 */
  providers: AiProvider[];
  /** 是否已绑定知识库：为 false 时蒸馏与检索都不可用。 */
  knowledge: boolean;
  /** 是否开启“成功回合结束自动蒸馏”。 */
  auto_distill: boolean;
}

/** 一次工具调用在界面上的折叠卡片。 */
export interface ToolTrace {
  /** 调用 ID，用于把 tool_result 对回 tool_call。 */
  call_id: string;
  /** 工具名。 */
  name: string;
  /** 原始参数。 */
  input: unknown;
  /** 结果：null 表示还在执行。 */
  ok: boolean | null;
  /** 结果正文（MCP content 数组）。 */
  content?: unknown;
}

/** 单轮对话在前端的可渲染状态。 */
export interface ChatRunState {
  /** run 状态。 */
  status: RunStatus;
  /** 已流式累积的文本。 */
  text: string;
  /** done 事件的最终文本；空串表示尚未结束。 */
  output: string;
  /** 失败原因。 */
  error: string | null;
  /** 停止原因；运行中为 null，老服务端可能缺省。 */
  stop_reason?: StopReason | null;
  /** 待确认动作。 */
  pending: PendingView | null;
  /** 工具调用轨迹，按出现顺序。 */
  tools: ToolTrace[];
  /** 已应用的最大事件序号。 */
  lastSeq: number;
  /**
   * 事件过期后的重同步提示；null 表示没有发生。
   *
   * 服务端保留窗口有限，客户端游标太旧时只能整体套用快照。
   * 这里保留提示而不是静默处理，让操作员知道中间可能有事件没看到。
   */
  resyncNotice: string | null;
}