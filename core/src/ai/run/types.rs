//! AI run 状态机共享数据结构、事件体与错误类型。
//!
//! 从 `run.rs` 拆出，使运行时编排与数据结构清晰分离。

use ai_core::budget::BudgetTier;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::provider::ProviderCapabilities;
use crate::ai::run_store::ToolCallStatus;
use crate::ai::state_machine::RunStatus;
use crate::ai::stop_reason::StopReason;

/// 每个 run 最多保留的事件条数；超出后丢最旧的。
pub const MAX_RUN_EVENTS: usize = 500;
/// 事件广播通道容量；慢客户端会收到 `Lagged`，可直接重连补拉。
pub(super) const EVENT_CHANNEL_CAPACITY: usize = 256;
/// 进程内最多保留的 run 数；超出时优先清理已结束的旧 run。
pub(super) const MAX_RETAINED_RUNS: usize = 200;

/// 一条 run 事件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    /// 单调递增序号，用于 SSE 补拉去重。
    pub seq: u64,
    /// 事件正文。
    #[serde(flatten)]
    pub body: RunEventBody,
}

/// 事件正文。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEventBody {
    /// 状态变化。
    Status {
        /// 新状态。
        status: RunStatus,
    },
    /// 模型文本增量。
    TextDelta {
        /// 增量文本。
        text: String,
    },
    /// 模型推理增量（部分供应商把「思考过程」放在独立字段里流式下发）。
    ///
    /// 与 `TextDelta` 分开走：推理只用于界面展示，不进正文、不落进最终 output。
    ReasoningDelta {
        /// 增量推理文本。
        text: String,
    },
    /// 模型请求调用工具。
    ToolCall {
        /// 调用 ID。
        call_id: String,
        /// 工具名。
        name: String,
        /// 参数。
        input: Value,
    },
    /// 工具执行结果。
    ToolResult {
        /// 调用 ID。
        call_id: String,
        /// 工具名。
        name: String,
        /// 是否成功。
        ok: bool,
        /// 工具结果的 content 数组（文本块与图片块混排）。
        content: Value,
    },
    /// 正常结束。
    Done {
        /// 终态。
        status: RunStatus,
        /// 最终文本。
        output: String,
        /// 停止原因；运行中不会出现该事件。
        stop_reason: Option<StopReason>,
        /// 预算与用量摘要。
        usage: UsageSummary,
    },
    /// 失败结束。
    Error {
        /// 稳定错误码。
        code: String,
        /// 中文说明。
        message: String,
    },
    /// 操作员从历史 run 恢复；新 run 继承旧 run 的会话与指令。
    Resumed {
        /// 被恢复的旧 run ID。
        from_run_id: String,
        /// 执行恢复的操作员。
        operator: String,
    },
}

/// 一次 run 的预算与用量摘要。
///
/// 历史 run 从数据库重建时没有 token 明细（表里不存 usage），这里回落到全 0；
/// 只有档位与有效预算能从当前 profile 重新算出来。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    /// 实际生效的预算档位（standard / extended / deep）。
    pub tier: String,
    /// 本次 run 的有效输入预算（token），已扣除输出预留与安全余量。
    pub effective_input_tokens: usize,
    /// 未被缓存命中的输入 token。
    pub input_tokens: u32,
    /// 模型生成的输出 token。
    pub output_tokens: u32,
    /// 命中缓存的输入 token。
    pub cached_input_tokens: u32,
    /// 按供应商单价估算的费用（美元）；未配置单价时为 0。
    pub estimated_cost_usd: f64,
}

/// 一次 run 的完整状态。
#[derive(Debug)]
pub struct RunState {
    /// run ID。
    pub run_id: String,
    /// 发起操作员。
    pub operator: String,
    /// 会话 ID；服务端生成或客户端续用且归属校验通过的 ID。
    pub session_id: String,
    /// 原始指令。
    pub instruction: String,
    /// 实际使用的供应商 ID（profile 里的 `Providers[].Id`）。
    pub provider: String,
    /// 实际使用的模型名。
    pub model: String,
    /// 当前状态。
    pub status: RunStatus,
    /// 创建时间（Unix 毫秒）。
    pub created_at_ms: u64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_ms: u64,
    /// 最终文本。
    pub output: String,
    /// 失败原因。
    pub error: Option<String>,
    /// 停止原因；运行中为 `None`。
    pub stop_reason: Option<StopReason>,
    /// 预算与用量摘要。
    pub usage: UsageSummary,
    /// 最近事件。
    pub events: Vec<RunEvent>,
    /// 当前事件环中仍可回放的最小序号；0 表示从未淘汰过事件。
    ///
    /// SSE 客户端携带的 `Last-Event-ID` 小于该值时，说明它需要的旧事件已被
    /// FIFO 淘汰，服务端必须发送 `resync` 与完整快照，不能静默跳过。
    pub events_min_seq: u64,
    /// 下一个事件序号。
    pub(super) next_seq: u64,
}

/// 对外的状态快照。
#[derive(Debug, Clone, Serialize)]
pub struct RunSnapshot {
    /// run ID。
    pub run_id: String,
    /// 发起操作员。
    pub operator: String,
    /// 会话 ID；服务端生成或客户端续用且归属校验通过的 ID。
    pub session_id: String,
    /// 原始指令。
    pub instruction: String,
    /// 实际使用的供应商 ID（profile 里的 `Providers[].Id`）。
    pub provider: String,
    /// 实际使用的模型名。
    pub model: String,
    /// 当前状态。
    pub status: RunStatus,
    /// 创建时间（Unix 毫秒）。
    pub created_at_ms: u64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_ms: u64,
    /// 最终文本。
    pub output: String,
    /// 失败原因。
    pub error: Option<String>,
    /// 停止原因；运行中为 `None`。
    pub stop_reason: Option<StopReason>,
    /// 预算与用量摘要。
    pub usage: UsageSummary,
    /// 当前事件环中仍可回放的最小序号；0 表示从未淘汰过事件。
    pub events_min_seq: u64,
    /// 最近事件（可按 `after` 过滤）。
    pub events: Vec<RunEvent>,
}

/// run 级错误。
#[derive(Debug, thiserror::Error)]
pub enum AiRunError {
    /// 未配置 AI 或缺少密钥。
    #[error("AI 不可用：{0}")]
    Disabled(String),
    /// 请求的供应商不在 profile 目录里。
    #[error("未知供应商：{0}")]
    UnknownProvider(String),
    /// 请求的模型不在该供应商的模型列表里。
    #[error("供应商 `{provider}` 不支持模型 `{model}`")]
    UnknownModel {
        /// 供应商 ID。
        provider: String,
        /// 请求的模型名。
        model: String,
    },
    /// run 不存在。
    #[error("run 不存在")]
    NotFound,
    /// 操作员与 run 发起人不一致。
    #[error("只有发起该 run 的操作员可以取消")]
    Forbidden,
    /// 当前状态不允许该操作。
    #[error("当前状态不允许该操作：{0}")]
    InvalidState(String),
    /// 状态机拒绝了这次跃迁；`code` 稳定为 `INVALID_TRANSITION`。
    #[error("非法状态跃迁：{from} -> {to}")]
    InvalidTransition {
        /// 跃迁前的状态。
        from: RunStatus,
        /// 被拒绝的目标状态。
        to: RunStatus,
    },
    /// 会话 ID 含不允许的字符或长度越界。
    #[error("会话 ID 不合法：{0}")]
    InvalidSessionId(String),
    /// 内部错误。
    #[error("AI 内部错误：{0}")]
    Internal(String),
    /// 预算档位字符串无法识别。
    #[error("未知预算档位：{0}")]
    InvalidTier(String),
    /// 启动前估算已超出有效输入预算。
    #[error("上下文超出预算（估算 {estimated} token，可用 {budget}）")]
    BudgetPreExceeded {
        /// 估算的输入 token。
        estimated: usize,
        /// 当前档位可用的输入 token。
        budget: usize,
    },
}

/// 工具调用占位结果，决定循环是执行、复用还是跳过本次调用。
#[derive(Debug, Clone)]
pub enum ToolClaim {
    /// 首次执行或明确失败后重试。
    Fresh,
    /// 之前已成功执行；直接复用缓存结果，不再调用工具。
    Reuse {
        /// 缓存的工具结果 content JSON，用于界面展示。
        content: Value,
        /// 缓存的模型可见文本，保留当时的结果外置句柄。
        model_text: String,
    },
    /// 状态未知、被放弃或参数冲突；跳过本次调用，避免重复副作用。
    Unresolved {
        /// 调用 ID。
        call_id: String,
        /// 工具名。
        tool: String,
        /// 持久化状态，用于日志与界面提示。
        status: ToolCallStatus,
    },
}

/// 用户在界面上选中的聚焦对象；空列表表示没有选中任何东西。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachedContext {
    /// 来源类别：session / file / log / knowledge / remote；未知类别按原样展示。
    pub kind: String,
    /// 界面展示文本；空串在前端与命令层都已被过滤，这里不应出现。
    pub label: String,
    /// 来源方附带的原始数据；当前只透传给模型侧注记，不解析。
    #[serde(default)]
    pub payload: Option<Value>,
}

/// run 启动参数：会话、供应商、模型与预算档位。
///
/// 用结构体而不是继续加参数，避免 7 个位置参数在调用点读不出含义。
#[derive(Debug, Clone, Default)]
pub struct StartRequestOptions {
    /// 沿用已有会话；`None` 时服务端生成 UUID。
    pub session_id: Option<String>,
    /// 显式指定供应商；`None` 时用 profile 默认。
    pub provider: Option<String>,
    /// 显式指定模型；`None` 时用供应商默认。
    pub model: Option<String>,
    /// 显式指定预算档位；`None` 时用 profile 的 ContextTier。
    pub tier: Option<BudgetTier>,
    /// 界面选中的聚焦对象；启动时装配进 system prompt，不写进历史消息。
    pub attached_context: Vec<AttachedContext>,
}

/// 状态接口里的单个供应商。
#[derive(Debug, Clone, Serialize)]
pub struct AiProviderStatus {
    /// 供应商 ID。
    pub id: String,
    /// 界面显示名。
    pub label: String,
    /// 协议类型。
    pub kind: String,
    /// 可选模型。
    pub models: Vec<String>,
    /// 默认模型。
    pub default_model: String,
    /// 是否有可用密钥。
    pub available: bool,
    /// 协议能力矩阵（工具调用、视觉、上下文上限等）。
    pub capabilities: ProviderCapabilities,
}

/// `GET /ai/status` 的响应。
#[derive(Debug, Clone, Serialize)]
pub struct AiStatusView {
    /// 至少一个供应商可用。
    pub available: bool,
    /// 未指定供应商时使用的 ID。
    pub default_provider: Option<String>,
    /// 供应商目录。
    pub providers: Vec<AiProviderStatus>,
    /// 知识库是否可用（绑定数据库后为 true）。
    pub knowledge: bool,
    /// 长期记忆库是否可用（绑定数据库后为 true）。
    pub memory: bool,
    /// 是否开启“成功回合结束自动蒸馏”。
    pub auto_distill: bool,
    /// 已加载的领域手册数量；0 表示没有可用手册。
    pub skills: usize,
}
