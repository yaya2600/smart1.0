// AI 对话面板的数据契约：字段与 Rust 侧 AI 命令返回的 JSON 一一对应。
//
// 事件是串行增量，前端只做「按 seq 去重 + 顺序应用」，不推断模型意图；
// 最终文本以 done 事件里的 output 为准，避免流式增量丢字。

/**
 * run 状态；与 `RunStatus` 的 snake_case 序列化一致。
 *
 * `done` 是升级前的旧编码，保留它是为了让本地缓存的历史快照仍能读回；
 * 新服务端输出 `completed`。
 */
export type RunStatus = "queued" | "running" | "suspended" | "completed" | "failed" | "cancelled" | "done";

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
  | "cancelled";

/**
 * 需要人工处置的工具调用；崩溃恢复后由 `ai_run` 的 tool_calls 动作返回。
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

/**
 * 一次 run 的预算与用量摘要；`done` 事件与快照都会带。
 *
 * 字段全部可选：老服务端不返回该结构时界面不显示用量条。
 */
export interface UsageSummary {
  /** 实际生效的预算档位（standard / extended / deep）。 */
  tier?: string;
  /** 本次 run 的有效输入预算（token）。 */
  effective_input_tokens?: number;
  /** 未被缓存命中的输入 token。 */
  input_tokens?: number;
  /** 模型生成的输出 token。 */
  output_tokens?: number;
  /** 命中缓存的输入 token。 */
  cached_input_tokens?: number;
  /** 按供应商单价估算的费用（美元）；未配置单价时为 0。 */
  estimated_cost_usd?: number;
}
/** 一条 run 事件；`type` 是 serde 的 tag 字段。 */
export type RunEvent =
  | { seq: number; type: "status"; status: RunStatus }
  | { seq: number; type: "text_delta"; text: string }
  /** 模型思考流；只给界面展示，不并入正文与最终文本。 */
  | { seq: number; type: "reasoning_delta"; text: string }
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
      type: "done";
      status: RunStatus;
      output: string;
      /** 停止原因；老服务端可能缺省。 */
      stop_reason?: StopReason | null;
      /** 预算与用量摘要；老服务端可能缺省。 */
      usage?: UsageSummary;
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

/** 一次 run 的快照；`ai_run` 的 get 动作返回的结构。 */
export interface RunSnapshot {
  /** run ID。 */
  run_id: string;
  /** 发起操作员。 */
  operator: string;
  /** 会话 ID；服务端生成或沿用客户端传入的 ID。 */
  session_id?: string;
  /** 原始指令。 */
  instruction: string;
  /** 实际使用的供应商 ID（设置里的供应商 Id）。 */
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
  /**
   * 当前事件环中仍可回放的最小序号；0 表示从未淘汰过事件。
   * 客户端游标小于它时，下一次连接会收到 `resync` 快照。
   */
  events_min_seq?: number;
  /** 本次返回的事件（按 after 过滤）。 */
  events: RunEvent[];
}

/** AI 状态响应里的单个供应商。 */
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

/** AI 可用性与供应商目录；`ai_run` 的 status 动作响应。 */
export interface AiStatus {
  /** 至少一个供应商可用时为 true。 */
  available: boolean;
  /** 未指定供应商时使用的 ID；未配置时为 null。 */
  default_provider: string | null;
  /** 设置里的供应商目录。 */
  providers: AiProvider[];
  /** 兼容旧字段：等同于 `memory`。 */
  knowledge: boolean;
  /** 是否已绑定长期记忆库：为 false 时自动蒸馏与记忆检索不可用。 */
  memory?: boolean;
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
  /** 模型思考流；只展示，`done` 到达后由事件层截断到上限，避免本地缓存膨胀。 */
  reasoning: string;
  /** done 事件的最终文本；空串表示尚未结束。 */
  output: string;
  /** 失败原因。 */
  error: string | null;
  /** 停止原因；运行中为 null，老服务端可能缺省。 */
  stop_reason?: StopReason | null;
  /**
   * 预算与用量摘要；只有 done 事件带着它到达时才写入。
   *
   * 老服务端不发 usage、历史轮次也可能缺这一项，界面按「没有就整块不显示」处理。
   */
  usage?: UsageSummary;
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
