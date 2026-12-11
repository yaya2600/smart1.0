//! AI run 状态机：内存态任务、事件流与取消。
//!
//! 一次 run 对应“一句自然语言 + 一个操作员”。绑定数据库后，run 摘要与事件环
//! 都写入 SQLite（见 [`super::run_store`]）；进程重启时未结束的 run 统一标成
//! `suspended`，由操作员决定是否继续。会话历史按 `session_id` 落盘，重启后仍能
//! 恢复模型上下文。高风险动作不设闸门：评估风险后直接执行并回报真实结果。
//! 工具执行直接走核心分发器（`CoreDispatch`），不再经过任何内部 HTTP。
//!
//! 事件流用 `tokio::sync::broadcast`，master 通过 SSE 订阅；同时保留
//! 最近 [`MAX_RUN_EVENTS`] 条事件，供轮询式客户端补拉。

mod event_sink;
mod prompt_assembly;
mod run_handle;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ai_core::budget::{BudgetTier, DEFAULT_RESERVE_OUTPUT_TOKENS, Pricing, effective_input_budget};
use red_cell_common::config::{AiConfig, AiProviderConfig, Profile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{RwLock, broadcast, watch};
use tracing::{info, warn};

pub use self::event_sink::EventStreamState;
use self::event_sink::spawn_periodic_event_pruner;
use self::prompt_assembly::{
    DISTILL_SYSTEM_PROMPT, DistillMode, MAX_DISTILL_TRANSCRIPT_CHARS, auto_distill_mode,
    build_system_prompt, derive_tool_scope, distill_round_in_background, has_tool_use,
    instruction_requires_tool, remember_session, render_attached_context, render_transcript,
};
pub use self::run_handle::RunHandle;

use crate::TeamserverError;
use crate::ai::agent_loop::{LoopConfig, LoopOutcome, run_loop};
use crate::ai::chat_store::ChatSessionStore;
use crate::ai::context_bridge;
use crate::ai::knowledge::{
    self, DistillResult, KnowledgeEntry, KnowledgeStore, MAX_INJECTED_KNOWLEDGE, NewKnowledge,
};
use crate::ai::memory::{
    MemoryEntry, MemoryScope, MemorySource, MemoryStore, MemoryTrust, NewMemory,
};
use crate::ai::provider::{ProviderCapabilities, ProviderClient, ProviderConfig, ProviderKind};
use crate::ai::run_store::{RunRecord, RunStore, ToolCallRecord, ToolCallStatus};
use crate::ai::skill::{
    self, MAX_INJECTED_SKILLS, SkillError, SkillListing, SkillRegistry, SkillWriteOutcome,
};
pub use crate::ai::state_machine::RunStatus;
use crate::ai::state_machine::transition;
use crate::ai::stop_reason::StopReason;
use crate::ai::time;
use crate::ai::tools::runtime::CoreDispatch;
use crate::ai::types::ChatMessage;

/// 每个 run 最多保留的事件条数；超出后丢最旧的。
pub const MAX_RUN_EVENTS: usize = 500;
/// 事件广播通道容量；慢客户端会收到 `Lagged`，可直接重连补拉。
const EVENT_CHANNEL_CAPACITY: usize = 256;
/// 进程内最多保留的 run 数；超出时优先清理已结束的旧 run。
const MAX_RETAINED_RUNS: usize = 200;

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

/// 从环境变量、界面保存的密钥或凭证文件解析供应商密钥。
///
/// 顺序固定：非空环境变量 → 界面保存的明文密钥 → `ApiKeyFile`。返回值只
/// 包含密钥本身；所有失败原因只提变量名与文件路径，绝不带出文件内容或密钥
/// 片段。
///
/// `base_dirs` 是相对 `ApiKeyFile` 的候选基准目录，按顺序追加在进程
/// 工作目录之后：Windows 双击 exe 时工作目录是 exe 目录，而 profile 常
/// 在仓库根，只按 cwd 解析会误判成「文件不存在」。
fn resolve_api_key(
    env_name: &str,
    db_secret: Option<&str>,
    file: &str,
    base_dirs: &[std::path::PathBuf],
) -> Result<Option<String>, String> {
    let env_name = env_name.trim();
    if !env_name.is_empty()
        && let Ok(value) = std::env::var(env_name)
    {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(Some(value.to_owned()));
        }
    }

    // 设置页填过的密钥优先于凭证文件；覆盖顺序写死在这里，别在调用方重复。
    if let Some(secret) = db_secret {
        let secret = secret.trim();
        if !secret.is_empty() {
            return Ok(Some(secret.to_owned()));
        }
    }

    let file = file.trim();
    if file.is_empty() {
        return Ok(None);
    }

    // 命中第一个真实存在的候选；都不存在时只报尝试过的路径，不带文件内容。
    let candidates = credential_path_candidates(file, base_dirs);
    for path in &candidates {
        if path.is_file() {
            let raw = std::fs::read_to_string(path)
                .map_err(|error| format!("读取凭证文件 `{}` 失败：{error}", path.display()))?;
            return match parse_credential_file(&raw) {
                Some(key) => Ok(Some(key)),
                None => Err(format!("凭证文件 `{}` 没有可用内容", path.display())),
            };
        }
    }
    let tried = candidates
        .iter()
        .map(|path| format!("`{}`", path.display()))
        .collect::<Vec<_>>()
        .join("、");
    Err(format!("读取凭证文件失败：以下路径都不存在：{tried}"))
}

/// 解析凭证文件内容。
///
/// 支持三种常见写法，取第一条有效行：
/// - 裸 key；
/// - `KEY=VALUE`；
/// - `export KEY=VALUE`。
///
/// 以 `#` 开头的行与空行忽略；值两侧的单双引号会被去掉。
fn parse_credential_file(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let value = line.split_once('=').map_or(line, |(_, value)| value).trim();
        let value = value.trim_matches(|character| character == '"' || character == '\'').trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

/// 生成 `ApiKeyFile` 的候选路径。
///
/// 绝对路径与 `~/` 开头的路径原样展开；相对路径先按进程工作目录（历史
/// 行为，保持已有部署不变），再按调用方给的基准目录逐个拼接。候选按
/// 顺序去重，避免 cwd 与基准目录相同导致重复尝试。
fn credential_path_candidates(
    file: &str,
    base_dirs: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    use std::path::Path;

    if Path::new(file).is_absolute() || file.starts_with("~/") || file.starts_with("~\\") {
        return vec![expand_home(file)];
    }

    let mut candidates: Vec<std::path::PathBuf> = Vec::with_capacity(base_dirs.len() + 1);
    candidates.push(std::path::PathBuf::from(file));
    for base in base_dirs {
        let candidate = base.join(file);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// 展开路径开头的 `~`，Windows 用 `USERPROFILE`，其余用 `HOME`。
fn expand_home(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        let home =
            std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
        return std::path::Path::new(&home).join(rest);
    }
    std::path::PathBuf::from(path)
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

/// 一个已加载的供应商条目。
///
/// `client` 为 `None` 表示 profile 里声明了它，但对应环境变量没有值；
/// 这种条目仍出现在状态接口里，让界面明确显示“该供应商不可用”。
struct ProviderEntry {
    /// 供应商 ID。
    id: String,
    /// 界面显示名；空串时前端回落到 ID。
    label: String,
    /// 协议类型字符串（openai / anthropic / mock）。
    kind: String,
    /// 协议能力矩阵，状态接口原样透出给界面做前置提示。
    capabilities: ProviderCapabilities,
    /// 允许选择的模型。
    models: Vec<String>,
    /// 默认模型。
    default_model: String,
    /// profile 覆盖的上下文窗口（token）；`None` 时只看协议能力。
    context_window_tokens: Option<usize>,
    /// profile 覆盖的输出预留（token）；`None` 时用默认预留。
    output_reserve_tokens: Option<usize>,
    /// 输入 token 单价（美元 / 百万 token）；`None` 表示未配置。
    input_price_per_million: Option<f64>,
    /// 输出 token 单价（美元 / 百万 token）；`None` 表示未配置。
    output_price_per_million: Option<f64>,
    /// 缓存命中输入 token 单价（美元 / 百万 token）；`None` 表示未配置。
    cached_input_price_per_million: Option<f64>,
    /// 已构造好的客户端；缺 key 时为 None。
    client: Option<Arc<ProviderClient>>,
    /// 不可用原因，供 503 文案展示。
    unavailable_reason: Option<String>,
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

/// 内置 AI 运行时：供应商目录、run 表、会话表。
pub struct AiRuntime {
    /// 已加载的供应商；空表示未配置。
    providers: Vec<ProviderEntry>,
    /// 默认供应商 ID。
    default_provider: Option<String>,
    /// profile 配置。
    config: Option<AiConfig>,
    /// 整体不可用原因，供接口返回明确错误。
    disabled_reason: Option<String>,
    /// 活跃与历史 run。
    runs: RwLock<HashMap<String, Arc<RunHandle>>>,
    /// 按 session_id 保存的对话历史（进程内缓存）。
    sessions: Arc<RwLock<HashMap<(String, String), Vec<ChatMessage>>>>,
    /// 会话历史落盘位置；未绑定数据库时为 None，只保留内存行为。
    chat_store: Option<ChatSessionStore>,
    /// 长期知识库；未绑定数据库时为 None，蒸馏与检索都不可用。
    knowledge_store: Option<KnowledgeStore>,
    /// 长期记忆库；未绑定数据库时为 None，`memory_*` 工具报不可用。
    memory_store: Option<MemoryStore>,
    /// run 状态与事件的落库入口；未绑定数据库时为 None。
    run_store: Option<RunStore>,
    /// 领域手册注册表；启动时扫描，运行期可读也可写（内部共享 `Arc<RwLock>`）。
    skill_registry: SkillRegistry,
    /// 周期性事件裁剪任务的停止哨兵；运行时释放时自动终止后台清理任务。
    _prune_stop_tx: Option<watch::Sender<bool>>,
}

impl std::fmt::Debug for AiRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiRuntime")
            .field("available", &self.available())
            .field("providers", &self.providers.len())
            .field("disabled_reason", &self.disabled_reason)
            .finish_non_exhaustive()
    }
}

/// 未配置模型服务时的统一提示；界面「系统设置 · 模型服务」就是唯一入口。
const DISABLED_REASON_NOT_CONFIGURED: &str = "系统设置 · 模型服务未配置";

impl AiRuntime {
    /// 构造禁用状态的运行时；测试与未配置 AI 的部署都走这里。
    pub fn disabled() -> Self {
        Self {
            providers: Vec::new(),
            default_provider: None,
            config: None,
            disabled_reason: Some(DISABLED_REASON_NOT_CONFIGURED.to_owned()),
            runs: RwLock::new(HashMap::new()),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            chat_store: None,
            knowledge_store: None,
            memory_store: None,
            run_store: None,
            skill_registry: SkillRegistry::empty(),
            _prune_stop_tx: None,
        }
    }

    /// 绑定 teamserver 数据库，启用会话历史持久化。
    ///
    /// 不绑定也能工作，只是保持旧行为：重启后模型上下文丢失。生产路径在
    /// `ApiRuntime::from_profile_with_database` 里调用；单测与无库场景不调用。
    #[must_use]
    pub fn with_database(mut self, database: &crate::database::Database) -> Self {
        self.chat_store = Some(ChatSessionStore::new(database.pool().clone()));
        self.knowledge_store = Some(KnowledgeStore::new(database.pool().clone()));
        let memory_store = MemoryStore::new(database.pool().clone());
        self.memory_store = Some(memory_store.clone());
        self.skill_registry = SkillRegistry::load_default();
        let run_store = RunStore::new(database.pool().clone());
        // 启动扫描：进程重启前还在跑的 run 一律降级为 suspended。
        // 这里不重放任何工具调用，恢复动作留给 `.20` 的显式流程。
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let store = run_store.clone();
            handle.spawn(async move {
                match store.suspend_interrupted(time::now_ms()).await {
                    Ok(0) => {}
                    Ok(count) => {
                        info!(count, "启动扫描：未结束的 AI run 已标记为 suspended");
                    }
                    Err(error) => warn!(%error, "启动扫描未结束 AI run 失败"),
                }
                // 未回填的工具调用意味着“可能已执行”：一律标 unknown，
                // 由操作员复核后决定重试或放弃，服务端绝不自动重放。
                // 记忆按过期时间清理；失败只告警，不影响启动。
                match memory_store.purge_expired().await {
                    Ok(0) => {}
                    Ok(count) => info!(count, "启动扫描：过期 AI 记忆已清理"),
                    Err(error) => warn!(%error, "启动扫描清理过期 AI 记忆失败"),
                } // 旧知识表一次性迁进记忆 global 作用域；幂等，重复启动不会重复写。
                match memory_store.import_legacy_knowledge().await {
                    Ok(0) => {}
                    Ok(count) => info!(count, "旧知识表已迁入记忆 global 作用域"),
                    Err(error) => warn!(%error, "旧知识表迁移失败，跳过"),
                }
                match store.mark_interrupted_tool_calls_unknown().await {
                    Ok(0) => {}
                    Ok(count) => {
                        info!(count, "启动扫描：未回填的 AI 工具调用已标记为 unknown");
                    }
                    Err(error) => warn!(%error, "启动扫描未回填工具调用失败"),
                }
                // 事件表按保留天数 + 单 run 上限裁剪；失败只影响表大小。
                match store.prune_events(time::now_ms()).await {
                    Ok(0) => {}
                    Ok(count) => info!(count, "启动扫描：过期 AI run 事件已清理"),
                    Err(error) => warn!(%error, "启动扫描清理 AI run 事件失败"),
                }
            });
        }
        self._prune_stop_tx = spawn_periodic_event_pruner(run_store.clone());
        self.run_store = Some(run_store);
        self
    }

    /// 按 profile 构造。
    ///
    /// 新版 `Providers` 非空时按目录逐项加载：缺 key 的供应商只标记为不可用，
    /// 不影响其他供应商；`Required = true` 时要求至少一个可用，否则启动失败。
    ///
    /// # Errors
    ///
    /// 配置非法、供应商类型未知、RNG 不可用或必填密钥全部缺失时返回错误。
    pub fn from_profile(profile: &Profile) -> Result<Self, TeamserverError> {
        Self::from_profile_with_base_dir(profile, None, None)
    }

    /// 按 profile 构造，并允许调用方给出相对 `ApiKeyFile` 的基准目录与
    /// 界面保存的密钥表。
    ///
    /// 单进程启动时传 profile 文件所在目录：Windows 双击 exe 的工作目录
    /// 是 exe 目录，profile 里的 `profiles/rc_ai_key.txt` 这类相对路径
    /// 只有从 profile 目录或其上级才能找到。`secret_override` 是
    /// “供应商 ID → 明文密钥”的映射，来自设置表；命中时优先于凭证文件，
    /// 但仍低于非空环境变量。旧签名转调本方法并传 `None`，保持已有调用方
    /// （含单测）行为不变。
    ///
    /// # Errors
    ///
    /// 与 [`Self::from_profile`] 相同。
    pub fn from_profile_with_base_dir(
        profile: &Profile,
        profile_dir: Option<&std::path::Path>,
        secret_override: Option<&HashMap<String, String>>,
    ) -> Result<Self, TeamserverError> {
        let Some(config) = profile.ai.clone() else {
            return Ok(Self::disabled());
        };

        // 相对 ApiKeyFile 的候选基准目录：profile 目录在前，其上级目录在后。
        // 当前仓库布局是 `<根>/profiles/xxx.yaotl` + `profiles/rc_ai_key.txt`，
        // 两者都需要覆盖。
        let mut base_dirs: Vec<std::path::PathBuf> = Vec::new();
        if let Some(dir) = profile_dir {
            base_dirs.push(dir.to_path_buf());
            if let Some(parent) = dir.parent()
                && !parent.as_os_str().is_empty()
                && parent != dir
            {
                base_dirs.push(parent.to_path_buf());
            }
        }

        // 统一成“供应商规格”列表：旧版单块视为一个 ID 为 default 的供应商。
        // 只有旧版单供应商确实填了 `base_url` 时才合成 default；若新版设置页仅保存预算
        // 或清空了所有供应商（`providers` 与 `base_url` 均为空），不能合成空 `base_url`
        // 的幽灵供应商，否则环境里有 `RC_AI_API_KEY` 时会在 `ProviderClient::new` 直接崩启动。
        let specs: Vec<AiProviderConfig> = if config.providers.is_empty() {
            if config.base_url.trim().is_empty() {
                Vec::new()
            } else {
                vec![AiProviderConfig {
                    id: "default".to_owned(),
                    label: "默认".to_owned(),
                    kind: config.provider.clone(),
                    base_url: config.base_url.clone(),
                    api_key_env: config.api_key_env.clone(),
                    api_key_file: config.api_key_file.clone(),
                    models: vec![config.model.clone()],
                    default_model: config.model.clone(),
                    max_tokens: config.max_tokens,
                    // 旧版单供应商配置没有这些新字段，统一按“未配置”处理。
                    context_window_tokens: None,
                    output_reserve_tokens: None,
                    input_price_per_million: None,
                    output_price_per_million: None,
                    cached_input_price_per_million: None,
                }]
            }
        } else {
            config.providers.clone()
        };

        let mut providers: Vec<ProviderEntry> = Vec::with_capacity(specs.len());
        let mut any_available = false;
        for spec in specs {
            let id = spec.id.trim().to_owned();
            let kind = ProviderKind::parse(&spec.kind).map_err(|error| {
                TeamserverError::Internal(format!("Ai.Providers `{id}`：{error}"))
            })?;
            // 密钥来源顺序：环境变量 → 设置页明文密钥 → 凭证文件。三者都没有
            // 时该供应商保持“已声明但不可用”，不影响其他供应商。
            let db_secret = secret_override.and_then(|map| map.get(&id)).map(String::as_str);
            let (client, unavailable_reason) =
                match resolve_api_key(&spec.api_key_env, db_secret, &spec.api_key_file, &base_dirs)
                {
                    Ok(Some(api_key)) => {
                        let client = ProviderClient::new(ProviderConfig {
                            kind,
                            base_url: spec.base_url.clone(),
                            api_key,
                            max_tokens: spec.max_tokens,
                        })
                        .map_err(|error| {
                            TeamserverError::Internal(format!("Ai.Providers `{id}`：{error}"))
                        })?;
                        (Some(Arc::new(client)), None)
                    }
                    Ok(None) => {
                        let reason = format!(
                            "供应商 `{id}` 未配置密钥：环境变量 `{}` 为空且未指定 ApiKeyFile",
                            spec.api_key_env
                        );
                        warn!("{reason}，该供应商不可用");
                        (None, Some(reason))
                    }
                    Err(detail) => {
                        let reason = format!("供应商 `{id}` 密钥读取失败：{detail}");
                        warn!("{reason}，该供应商不可用");
                        (None, Some(reason))
                    }
                };
            any_available |= client.is_some();

            let label = if spec.label.trim().is_empty() {
                id.clone()
            } else {
                spec.label.trim().to_owned()
            };
            providers.push(ProviderEntry {
                id,
                label,
                kind: kind.as_str().to_owned(),
                models: spec
                    .models
                    .iter()
                    .map(|model| model.trim().to_owned())
                    .filter(|model| !model.is_empty())
                    .collect(),
                default_model: spec.default_model.trim().to_owned(),
                context_window_tokens: spec.context_window_tokens,
                output_reserve_tokens: spec.output_reserve_tokens,
                input_price_per_million: spec.input_price_per_million,
                output_price_per_million: spec.output_price_per_million,
                cached_input_price_per_million: spec.cached_input_price_per_million,
                capabilities: kind.capabilities(),
                client,
                unavailable_reason,
            });
        }

        if config.required && !any_available {
            let ids: Vec<&str> = providers.iter().map(|provider| provider.id.as_str()).collect();
            return Err(TeamserverError::Internal(format!(
                "AI 已配置 Required=true，但没有任何可用供应商（{}）",
                ids.join(", ")
            )));
        }

        let default_provider = {
            let requested = config.default_provider.trim();
            if !requested.is_empty() && providers.iter().any(|provider| provider.id == requested) {
                Some(requested.to_owned())
            } else {
                providers.first().map(|provider| provider.id.clone())
            }
        };

        let disabled_reason = (!any_available).then(|| {
            let joined = providers
                .iter()
                .filter_map(|provider| provider.unavailable_reason.clone())
                .collect::<Vec<_>>()
                .join("；");
            if joined.is_empty() { "尚未配置 AI 供应商".to_owned() } else { joined }
        });

        Ok(Self {
            providers,
            default_provider,
            config: Some(config),
            disabled_reason,
            runs: RwLock::new(HashMap::new()),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            chat_store: None,
            knowledge_store: None,
            memory_store: None,
            run_store: None,
            skill_registry: SkillRegistry::load_default(),
            _prune_stop_tx: None,
        })
    }

    /// 解析供应商与模型：显式请求优先，其次 profile 默认值，最后回落到目录第一项。
    ///
    /// run 与蒸馏共用这一套规则，避免两个入口对同一个模型名给出不同结果。
    fn resolve_provider(
        &self,
        provider: Option<String>,
        model: Option<String>,
    ) -> Result<(Arc<ProviderClient>, String, String), AiRunError> {
        if self.config.is_none() {
            return Err(AiRunError::Disabled(DISABLED_REASON_NOT_CONFIGURED.to_owned()));
        }
        if self.providers.is_empty() {
            return Err(AiRunError::Disabled(
                self.disabled_reason.clone().unwrap_or_else(|| "AI 未启用".to_owned()),
            ));
        }

        let requested_provider = provider.as_deref().map(str::trim).filter(|id| !id.is_empty());
        let provider_id = match requested_provider {
            Some(id) => {
                if !self.providers.iter().any(|entry| entry.id == id) {
                    return Err(AiRunError::UnknownProvider(id.to_owned()));
                }
                id.to_owned()
            }
            None => self
                .default_provider
                .clone()
                .filter(|id| self.providers.iter().any(|entry| entry.id == *id))
                .or_else(|| self.providers.first().map(|entry| entry.id.clone()))
                .ok_or_else(|| AiRunError::Disabled("没有任何已配置的供应商".to_owned()))?,
        };
        let entry = self
            .providers
            .iter()
            .find(|entry| entry.id == provider_id)
            .ok_or_else(|| AiRunError::UnknownProvider(provider_id.clone()))?;

        let requested_model = model.as_deref().map(str::trim).filter(|name| !name.is_empty());
        let model_name = match requested_model {
            Some(name) => {
                if !entry.models.iter().any(|allowed| allowed == name) {
                    return Err(AiRunError::UnknownModel {
                        provider: provider_id,
                        model: name.to_owned(),
                    });
                }
                name.to_owned()
            }
            None => {
                if entry.models.iter().any(|allowed| allowed == &entry.default_model) {
                    entry.default_model.clone()
                } else {
                    entry.models.first().cloned().ok_or_else(|| {
                        AiRunError::Disabled(format!("供应商 `{}` 没有配置可用模型", entry.id))
                    })?
                }
            }
        };
        let Some(client) = entry.client.clone() else {
            return Err(AiRunError::Disabled(
                entry
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| format!("供应商 `{}` 不可用", entry.id)),
            ));
        };
        Ok((client, entry.id.clone(), model_name))
    }

    /// 知识库是否可用；master 用它决定是否显示“蒸馏 / 知识库”入口。
    pub fn knowledge_available(&self) -> bool {
        self.knowledge_store.is_some()
    }

    /// 列出知识条目；`query` 为空时按更新时间倒序。
    ///
    /// # Errors
    ///
    /// 未绑定数据库或 SQLite 查询失败时返回错误。
    pub async fn knowledge_list(
        &self,
        query: Option<String>,
        limit: usize,
    ) -> Result<Vec<KnowledgeEntry>, AiRunError> {
        let store = self.require_knowledge_store()?;
        store.list(query.as_deref(), limit).await.map_err(AiRunError::Internal)
    }

    /// 写入候选知识；同标题会更新而不是新增。
    ///
    /// # Errors
    ///
    /// 会话 ID 非法、条目为空或 SQLite 写入失败时返回错误。
    pub async fn knowledge_insert(
        &self,
        session_id: Option<String>,
        entries: Vec<NewKnowledge>,
        operator: &str,
    ) -> Result<Vec<KnowledgeEntry>, AiRunError> {
        if let Some(id) = session_id.as_deref() {
            ChatSessionStore::validate_session_id(id).map_err(AiRunError::InvalidSessionId)?;
        }
        let store = self.require_knowledge_store()?;
        store
            .insert_manual(session_id.as_deref(), &entries, operator)
            .await
            .map_err(AiRunError::Internal)
    }

    /// 删除一条知识；返回是否真的删掉了。
    ///
    /// # Errors
    ///
    /// 未绑定数据库或 SQLite 写入失败时返回错误。
    pub async fn knowledge_delete(&self, id: i64) -> Result<bool, AiRunError> {
        let store = self.require_knowledge_store()?;
        store.delete(id).await.map_err(AiRunError::Internal)
    }

    /// 蒸馏一个会话：调用模型提炼候选，**不写库**。
    ///
    /// 候选由界面确认后再走 [`Self::knowledge_insert`]，避免把一次性结论
    /// 直接固化成长期记忆。
    ///
    /// # Errors
    ///
    /// 会话 ID 非法、历史为空、知识库不可用或模型调用失败时返回错误。
    pub async fn distill(
        &self,
        operator: &str,
        session_id: &str,
        provider: Option<String>,
        model: Option<String>,
    ) -> Result<DistillResult, AiRunError> {
        ChatSessionStore::validate_session_id(session_id).map_err(AiRunError::InvalidSessionId)?;
        // 先确认知识库可用，避免白花一次模型调用。
        self.require_knowledge_store()?;

        // 按 (操作员, 会话 ID) 读取：别人的会话在这里等价于不存在。
        let history = self.load_history(operator, session_id).await;
        if history.is_empty() {
            return Err(AiRunError::Internal(
                "会话不存在或不属于当前操作员，没有可蒸馏的历史".to_owned(),
            ));
        }

        let (client, provider_name, model_name) = self.resolve_provider(provider, model)?;
        let transcript = render_transcript(&history, MAX_DISTILL_TRANSCRIPT_CHARS);
        let messages = vec![ChatMessage::user_text(format!(
            "以下是需要蒸馏的会话记录：

{transcript}"
        ))];
        let mut ignore = |_delta: &str| {};
        let turn = client
            .complete_turn(
                &model_name,
                DISTILL_SYSTEM_PROMPT,
                &messages,
                &[],
                false,
                &mut ignore,
                &mut |_: &str| {},
            )
            .await
            .map_err(|error| AiRunError::Internal(format!("蒸馏调用失败：{error}")))?;
        let entries = knowledge::parse_candidates(&turn.text).map_err(|error| {
            warn!(session_id, %error, "AI 蒸馏结果解析失败");
            AiRunError::Internal(error)
        })?;
        info!(
            session_id,
            provider = %provider_name,
            model = %model_name,
            candidates = entries.len(),
            "AI 会话蒸馏完成"
        );
        Ok(DistillResult {
            session_id: session_id.to_owned(),
            provider: provider_name,
            model: model_name,
            entries,
        })
    }

    /// 取知识库句柄；未绑定数据库时给出明确原因。
    fn require_knowledge_store(&self) -> Result<&KnowledgeStore, AiRunError> {
        self.knowledge_store
            .as_ref()
            .ok_or_else(|| AiRunError::Disabled("知识库未绑定数据库".to_owned()))
    }

    /// 记忆库是否可用。
    pub fn memory_available(&self) -> bool {
        self.memory_store.is_some()
    }

    /// 列出某个作用域的记忆；`limit` 由调用方钳到列表上限。
    ///
    /// # Errors
    ///
    /// 未绑定数据库或 SQLite 查询失败时返回错误。
    pub async fn memory_list(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, AiRunError> {
        let store = self.require_memory_store()?;
        store.list(scope, scope_key, limit).await.map_err(AiRunError::Internal)
    }

    /// 列出某个标题的历史版本链（含被覆盖的旧值与墓碑），按写入顺序倒序。
    ///
    /// 检索默认只看当前有效值；需要回溯「这条结论以前是什么」时才调这里。
    ///
    /// # Errors
    ///
    /// 未绑定数据库或 SQLite 查询失败时返回错误。
    pub async fn memory_history(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        title: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, AiRunError> {
        let store = self.require_memory_store()?;
        store.history(scope, scope_key, title, limit).await.map_err(AiRunError::Internal)
    }

    /// 写入一条记忆；同作用域同标题改为更新。
    ///
    /// # Errors
    ///
    /// 内容为空、命中敏感形态或 SQLite 写入失败时返回错误。
    pub async fn memory_write(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        agent_id: &str,
        entry: NewMemory,
        source: MemorySource,
        trust: MemoryTrust,
        _operator: &str,
    ) -> Result<MemoryEntry, AiRunError> {
        let store = self.require_memory_store()?;
        let saved = store
            .write(scope, scope_key, agent_id, &entry, source, trust)
            .await
            .map_err(AiRunError::Internal)?;
        Ok(saved)
    }

    /// 删除一条记忆；返回是否真的删掉了。
    ///
    /// # Errors
    ///
    /// 未绑定数据库或 SQLite 写入失败时返回错误。
    pub async fn memory_delete(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        id: i64,
        _operator: &str,
    ) -> Result<bool, AiRunError> {
        let store = self.require_memory_store()?;
        let deleted = store.delete(scope, scope_key, id).await.map_err(AiRunError::Internal)?;
        Ok(deleted)
    }

    /// 导出某个作用域的全部记忆（带版本号，便于离线核对）。
    ///
    /// # Errors
    ///
    /// 未绑定数据库或 SQLite 查询失败时返回错误。
    pub async fn memory_export(
        &self,
        scope: MemoryScope,
        scope_key: &str,
    ) -> Result<Value, AiRunError> {
        let store = self.require_memory_store()?;
        store.export(scope, scope_key).await.map_err(AiRunError::Internal)
    }

    /// 取记忆库句柄；未绑定数据库时给出明确原因。
    fn require_memory_store(&self) -> Result<&MemoryStore, AiRunError> {
        self.memory_store
            .as_ref()
            .ok_or_else(|| AiRunError::Disabled("记忆库未绑定数据库".to_owned()))
    }

    /// 是否至少有一个供应商可用。
    pub fn available(&self) -> bool {
        self.providers.iter().any(|provider| provider.client.is_some())
    }

    /// 状态接口视图。
    pub fn status_view(&self) -> AiStatusView {
        AiStatusView {
            available: self.available(),
            default_provider: self.default_provider.clone(),
            providers: self
                .providers
                .iter()
                .map(|provider| AiProviderStatus {
                    id: provider.id.clone(),
                    label: provider.label.clone(),
                    kind: provider.kind.clone(),
                    models: provider.models.clone(),
                    default_model: provider.default_model.clone(),
                    available: provider.client.is_some(),
                    capabilities: provider.capabilities,
                })
                .collect(),
            knowledge: self.knowledge_available(),
            memory: self.memory_available(),
            auto_distill: self.config.as_ref().is_some_and(|config| config.auto_distill),
            skills: self.skill_registry.cached_len(),
        }
    }

    /// 列出已加载的领域手册摘要与被拒条目，供 `GET /ai/skills` 使用。
    pub async fn skills_listing(&self) -> SkillListing {
        self.skill_registry.listing().await
    }

    /// 读取单个技能原文；供设置页编辑器与 AI 读取工具共用。
    pub async fn skill_read(&self, name: &str) -> Result<String, SkillError> {
        self.skill_registry.read_skill(name).await
    }

    /// 新建或覆盖技能；写盘、留历史与重扫都由注册表负责。
    pub async fn skill_write(
        &self,
        name: &str,
        content: &str,
    ) -> Result<SkillWriteOutcome, SkillError> {
        self.skill_registry.upsert_skill(name, content).await
    }

    /// 删除技能；不做确认弹窗，调用方已经是用户的显式动作。
    pub async fn skill_delete(&self, name: &str) -> Result<bool, SkillError> {
        self.skill_registry.delete_skill(name).await
    }

    /// 读取会话历史：数据库优先，空则回退进程内缓存。
    ///
    /// 重启后内存缓存必然为空，落盘记录是唯一来源；首次写入数据库之前，
    /// 同一进程内的缓存仍然有效，两条路径合起来不丢历史。
    async fn load_history(&self, operator: &str, session_id: &str) -> Vec<ChatMessage> {
        let persisted = match &self.chat_store {
            Some(store) => store.load(operator, session_id).await,
            None => Vec::new(),
        };
        if !persisted.is_empty() {
            return persisted;
        }
        // 内存缓存同样按 (操作员, 会话 ID) 分键，避免进程内横向串话。
        self.sessions
            .read()
            .await
            .get(&(operator.to_owned(), session_id.to_owned()))
            .cloned()
            .unwrap_or_default()
    }

    /// 启动一次 run。
    ///
    /// # Errors
    ///
    /// AI 未启用（系统设置里没有模型服务）、指令为空或内部状态异常时返回错误。
    pub async fn start(
        &self,
        instruction: String,
        operator: String,
        options: StartRequestOptions,
        core: Arc<dyn CoreDispatch>,
    ) -> Result<RunSnapshot, AiRunError> {
        let Some(config) = self.config.clone() else {
            return Err(AiRunError::Disabled(DISABLED_REASON_NOT_CONFIGURED.to_owned()));
        };
        if instruction.trim().is_empty() {
            return Err(AiRunError::Internal("instruction 不能为空".to_owned()));
        }
        if self.providers.is_empty() {
            return Err(AiRunError::Disabled(
                self.disabled_reason.clone().unwrap_or_else(|| "AI 未启用".to_owned()),
            ));
        }

        // 预算档位：显式请求优先，其次系统设置里保存的 ContextTier（启动时已写回
        // cfg）；无法识别的档位回落到标准档。
        let tier = match options.tier {
            Some(tier) => tier,
            None => BudgetTier::parse(&config.context_tier).unwrap_or_else(|| {
                warn!(tier = %config.context_tier, "未知 ContextTier，回落到标准档");
                BudgetTier::Standard
            }),
        };

        // 供应商与模型：run 与蒸馏共用同一套解析规则。
        let (provider_client, provider_name, model_name) =
            self.resolve_provider(options.provider, options.model)?;
        // 预算字段不在 `ProviderClient` 上，按 ID 回查条目；上面已保证它存在。
        let entry = self
            .providers
            .iter()
            .find(|entry| entry.id == provider_name)
            .ok_or_else(|| AiRunError::UnknownProvider(provider_name.clone()))?;
        // 真实窗口 = min(协议能力, 供应商覆盖值, 系统设置里的全局上限)，任何一层都不能被放大。
        // 这里的 `config.max_context_tokens` 与下面的 `config.max_run_cost_usd` 都来自
        // 设置表 `ai.budget.*`，启动时已由 boot 写回 cfg。
        let capability_window =
            usize::try_from(entry.capabilities.max_context_tokens).unwrap_or(usize::MAX);
        let context_window_tokens = capability_window
            .min(entry.context_window_tokens.unwrap_or(usize::MAX))
            .min(config.max_context_tokens);
        let output_reserve_tokens =
            entry.output_reserve_tokens.unwrap_or(DEFAULT_RESERVE_OUTPUT_TOKENS);
        let effective_input_tokens =
            effective_input_budget(tier, context_window_tokens, output_reserve_tokens);

        // 会话 ID：客户端可以续用自己之前的会话；未提供时由服务端生成 UUID。
        // 命中其他操作员的 ID 一律拒绝，不确认对方会话是否存在。
        let session_id = match options.session_id {
            Some(id) => {
                ChatSessionStore::validate_session_id(&id).map_err(AiRunError::InvalidSessionId)?;
                if let Some(store) = self.chat_store.as_ref()
                    && store.owned_by_other(&operator, &id).await.map_err(AiRunError::Internal)?
                {
                    return Err(AiRunError::Forbidden);
                }
                id
            }
            None => uuid::Uuid::new_v4().to_string(),
        };

        let run_id = uuid::Uuid::new_v4().to_string();
        let history = self.load_history(&operator, &session_id).await;

        // 启动前先粗估一次：系统提示词在后台任务里才装配，这里用指令本身作占位，
        // 先把明显放不下的请求挡在门外，避免白发一次必然被截断的上游调用。
        let estimated_input_tokens = context_bridge::estimate_tokens(&instruction, &history);
        if estimated_input_tokens >= effective_input_tokens {
            return Err(AiRunError::BudgetPreExceeded {
                estimated: estimated_input_tokens,
                budget: effective_input_tokens,
            });
        }

        // 未配置任何单价时费用闸门恒为 0；token 用量照常记录。
        let pricing = if entry.input_price_per_million.is_none()
            && entry.output_price_per_million.is_none()
            && entry.cached_input_price_per_million.is_none()
        {
            info!(provider = %provider_name, "供应商未配置单价，费用闸门不生效");
            Pricing::new(0.0, 0.0, 0.0)
        } else {
            Pricing::new(
                entry.input_price_per_million.unwrap_or(0.0),
                entry.output_price_per_million.unwrap_or(0.0),
                entry.cached_input_price_per_million.unwrap_or(0.0),
            )
        };
        let cost_limit_usd = config.max_run_cost_usd;

        let handle = Arc::new(RunHandle::new(
            RunState {
                run_id: run_id.clone(),
                operator: operator.clone(),
                session_id: session_id.clone(),
                instruction: instruction.clone(),
                provider: provider_name.clone(),
                model: model_name.clone(),
                status: RunStatus::Running,
                created_at_ms: time::now_ms(),
                updated_at_ms: time::now_ms(),
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary {
                    tier: tier.as_str().to_owned(),
                    effective_input_tokens,
                    ..Default::default()
                },
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            self.run_store.clone(),
        ));

        // 先落一行 run 摘要：即使进程在模型返回前崩溃，重启后也能看到这次请求。
        if let Some(store) = self.run_store.as_ref() {
            let now = time::now_ms();
            let record = RunRecord {
                run_id: run_id.clone(),
                operator: operator.clone(),
                session_id: session_id.clone(),
                instruction: instruction.clone(),
                provider: provider_name.clone(),
                model: model_name.clone(),
                status: RunStatus::Running,
                output: String::new(),
                error: None,
                stop_reason: None,
                created_at_ms: now,
                updated_at_ms: now,
                heartbeat_at_ms: now,
            };
            if let Err(error) = store.save_run(&record).await {
                warn!(%run_id, %error, "AI run 初始记录落库失败");
            }
        }

        {
            let mut runs = self.runs.write().await;
            prune_runs(&mut runs);
            runs.insert(run_id.clone(), handle.clone());
        }

        let sessions = Arc::clone(&self.sessions);
        let chat_store = self.chat_store.clone();
        let knowledge_store = self.knowledge_store.clone();
        let memory_store = self.memory_store.clone();
        // 聚焦对象只随本次 run 使用，不落库、不进会话历史。
        let attached_context = options.attached_context;
        let skill_registry = self.skill_registry.clone();
        let session_for_task = session_id.clone();
        tokio::spawn(async move {
            drive(
                provider_client,
                provider_name,
                model_name,
                config,
                tier,
                context_window_tokens,
                output_reserve_tokens,
                cost_limit_usd,
                pricing,
                handle,
                core,
                instruction,
                history,
                session_for_task,
                sessions,
                chat_store,
                knowledge_store,
                memory_store,
                skill_registry,
                attached_context,
            )
            .await;
        });

        let handle = self.runs.read().await.get(&run_id).cloned().ok_or(AiRunError::NotFound)?;
        Ok(handle.snapshot(None).await)
    }

    /// 读取快照。
    ///
    /// # Errors
    ///
    /// run 不存在时返回 [`AiRunError::NotFound`]；调用者不是发起人时返回
    /// [`AiRunError::Forbidden`]。
    pub async fn snapshot(
        &self,
        run_id: &str,
        operator: &str,
        after: Option<u64>,
    ) -> Result<RunSnapshot, AiRunError> {
        let handle = self.handle(run_id).await?;
        handle.snapshot_for(operator, after).await
    }

    /// 订阅事件。
    ///
    /// # Errors
    ///
    /// run 不存在时返回 [`AiRunError::NotFound`]；调用者不是发起人时返回
    /// [`AiRunError::Forbidden`]。
    pub async fn subscribe(
        &self,
        run_id: &str,
        operator: &str,
    ) -> Result<broadcast::Receiver<RunEvent>, AiRunError> {
        let handle = self.handle(run_id).await?;
        handle.subscribe_for(operator).await
    }

    /// 按游标补拉事件；用于 SSE 重连与广播 `Lagged` 恢复。
    ///
    /// # Errors
    ///
    /// run 不存在或调用者不是发起人时返回错误。
    pub async fn backfill_events(
        &self,
        run_id: &str,
        operator: &str,
        after: Option<u64>,
    ) -> Result<(RunSnapshot, Vec<RunEvent>, bool), AiRunError> {
        let handle = self.handle(run_id).await?;
        handle.backfill_after(operator, after).await
    }

    /// 取消 run。
    ///
    /// # Errors
    ///
    /// run 不存在或操作员不匹配时返回错误。
    pub async fn cancel(&self, run_id: &str, operator: &str) -> Result<RunSnapshot, AiRunError> {
        let handle = self.handle(run_id).await?;
        {
            let state = handle.state.lock().await;
            if state.operator != operator {
                return Err(AiRunError::Forbidden);
            }
        }
        let previous = handle.status().await;
        handle.cancel();
        // 内存中的 run 由 drive 收尾；suspended/queued 没有后台任务，必须这里落终态。
        if matches!(previous, RunStatus::Suspended | RunStatus::Queued) {
            handle.finish_without_loop(RunStatus::Cancelled, StopReason::Cancelled).await;
        }
        Ok(handle.snapshot(None).await)
    }

    /// 从历史 run 恢复：沿用原会话与指令，启动一个新的 run 继续执行。
    ///
    /// 不重放旧 run 的任何工具调用；旧 run 里未回填的调用已被启动扫描标成
    /// `unknown`，需要操作员先人工处置。恢复动作会在新 run 的事件流里写入
    /// `resumed`，并记录恢复人。
    ///
    /// # Errors
    ///
    /// 恢复不继承旧 run 的预算档位：回落到 profile 的 ContextTier；deep 档仍需
    /// 操作员重新显式确认，恢复动作不代签。
    ///
    /// # Errors
    ///
    /// run 不存在、操作员不匹配、状态不是 `suspended`、或 AI 未配置时返回错误。
    pub async fn resume(
        &self,
        run_id: &str,
        operator: &str,
        core: Arc<dyn CoreDispatch>,
    ) -> Result<RunSnapshot, AiRunError> {
        let Some(store) = self.run_store.as_ref() else {
            return Err(AiRunError::Disabled("恢复需要数据库持久化".to_owned()));
        };
        let record = store
            .load_run(run_id)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))?
            .ok_or(AiRunError::NotFound)?;
        if record.operator != operator {
            return Err(AiRunError::Forbidden);
        }
        if record.status != RunStatus::Suspended {
            return Err(AiRunError::InvalidState(format!("{:?}", record.status)));
        }

        let snapshot = self
            .start(
                record.instruction.clone(),
                operator.to_owned(),
                StartRequestOptions {
                    session_id: Some(record.session_id.clone()),
                    provider: Some(record.provider.clone()),
                    model: Some(record.model.clone()),
                    // 恢复不继承旧 run 的档位：回落到 profile 的 ContextTier。
                    tier: None,
                    // 恢复不继承旧 run 的界面选中对象：需用户重新选择。
                    attached_context: Vec::new(),
                },
                core,
            )
            .await?;

        // 新 run 已进入内存表；补一条恢复事件，审计里能追到“从哪次 run 恢复”。
        if let Some(handle) = self.runs.read().await.get(&snapshot.run_id).cloned() {
            handle
                .emit(RunEventBody::Resumed {
                    from_run_id: run_id.to_owned(),
                    operator: operator.to_owned(),
                })
                .await;
        }
        info!(from_run_id = run_id, new_run_id = %snapshot.run_id, operator, "AI run 已恢复");
        Ok(snapshot)
    }

    /// 列出某次 run 里需要人工处置的工具调用。
    ///
    /// # Errors
    ///
    /// run 不存在或操作员不匹配时返回错误。
    pub async fn unresolved_tool_calls(
        &self,
        run_id: &str,
        operator: &str,
    ) -> Result<Vec<ToolCallRecord>, AiRunError> {
        let Some(store) = self.run_store.as_ref() else {
            return Ok(Vec::new());
        };
        let record = store
            .load_run(run_id)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))?
            .ok_or(AiRunError::NotFound)?;
        if record.operator != operator {
            return Err(AiRunError::Forbidden);
        }
        store
            .load_unresolved_tool_calls(run_id)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))
    }

    /// 人工处置一条未知调用：`retry=true` 允许重试，`false` 标记放弃。
    ///
    /// # Errors
    ///
    /// run 不存在、操作员不匹配或调用记录不存在时返回错误。
    pub async fn resolve_tool_call(
        &self,
        run_id: &str,
        operator: &str,
        call_id: &str,
        retry: bool,
    ) -> Result<Vec<ToolCallRecord>, AiRunError> {
        let Some(store) = self.run_store.as_ref() else {
            return Err(AiRunError::Disabled("人工处置需要数据库持久化".to_owned()));
        };
        let record = store
            .load_run(run_id)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))?
            .ok_or(AiRunError::NotFound)?;
        if record.operator != operator {
            return Err(AiRunError::Forbidden);
        }
        let changed = store
            .resolve_tool_call(run_id, call_id, retry)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))?;
        if !changed {
            return Err(AiRunError::Internal(format!("工具调用不存在：{call_id}")));
        }
        info!(run_id, call_id, retry, operator, "操作员已处置未知工具调用");
        store
            .load_unresolved_tool_calls(run_id)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))
    }

    /// 取 run 句柄；内存里没有时从数据库重建只读句柄。
    ///
    /// 重启后内存表必然为空。此时仍要能查询历史 run 的快照与事件，
    /// 否则 master 刷新一次就只剩“run 不存在”。
    async fn handle(&self, run_id: &str) -> Result<Arc<RunHandle>, AiRunError> {
        if let Some(handle) = self.runs.read().await.get(run_id).cloned() {
            return Ok(handle);
        }
        let Some(store) = self.run_store.as_ref() else {
            return Err(AiRunError::NotFound);
        };
        let record = store
            .load_run(run_id)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))?
            .ok_or(AiRunError::NotFound)?;

        let raw_events = store
            .load_events(run_id, None)
            .await
            .map_err(|error| AiRunError::Internal(error.to_string()))?;
        let mut events = Vec::with_capacity(raw_events.len());
        for raw in raw_events {
            match serde_json::from_str::<RunEventBody>(&raw.body_json) {
                Ok(body) => events.push(RunEvent { seq: raw.seq, body }),
                Err(error) => {
                    warn!(run_id, seq = raw.seq, %error, "AI run 事件 JSON 损坏，跳过");
                }
            }
        }

        Ok(Arc::new(RunHandle::from_record(record, events, Some(store.clone()))))
    }
}

/// 按当前状态构造快照；调用方负责先完成归属校验。
fn build_snapshot(state: &RunState, after: Option<u64>) -> RunSnapshot {
    let events: Vec<RunEvent> = state
        .events
        .iter()
        .filter(|event| after.is_none_or(|seq| event.seq > seq))
        .cloned()
        .collect();
    RunSnapshot {
        run_id: state.run_id.clone(),
        operator: state.operator.clone(),
        session_id: state.session_id.clone(),
        instruction: state.instruction.clone(),
        provider: state.provider.clone(),
        model: state.model.clone(),
        status: state.status,
        created_at_ms: state.created_at_ms,
        updated_at_ms: state.updated_at_ms,
        output: state.output.clone(),
        error: state.error.clone(),
        stop_reason: state.stop_reason,
        usage: state.usage.clone(),
        events_min_seq: state.events_min_seq,
        events,
    }
}

/// 清理超出上限的旧 run，优先删除已结束的。
fn prune_runs(runs: &mut HashMap<String, Arc<RunHandle>>) {
    if runs.len() < MAX_RETAINED_RUNS {
        return;
    }

    // 先按创建时间收集候选；已结束的优先，其次是最老的。
    let mut finished: Vec<String> = Vec::new();
    let mut oldest: Option<(String, u64)> = None;
    for (run_id, handle) in runs.iter() {
        // 这里只做近似判断：拿不到异步锁时按最老处理已足够安全。
        let created_at = handle
            .state
            .try_lock()
            .map(|state| (state.created_at_ms, state.status.is_terminal()))
            .unwrap_or((0, true));
        if created_at.1 {
            finished.push(run_id.clone());
        } else if oldest.as_ref().is_none_or(|(_, time)| created_at.0 < *time) {
            oldest = Some((run_id.clone(), created_at.0));
        }
    }

    for run_id in finished {
        if runs.len() < MAX_RETAINED_RUNS {
            return;
        }
        runs.remove(&run_id);
    }
    if runs.len() >= MAX_RETAINED_RUNS
        && let Some((run_id, _)) = oldest
    {
        runs.remove(&run_id);
    }
}

/// 后台驱动一次 run。
#[allow(clippy::too_many_arguments)]
async fn drive(
    provider: Arc<ProviderClient>,
    provider_name: String,
    model: String,
    config: AiConfig,
    tier: BudgetTier,
    context_window_tokens: usize,
    output_reserve_tokens: usize,
    cost_limit_usd: Option<f64>,
    pricing: Pricing,
    handle: Arc<RunHandle>,
    core: Arc<dyn CoreDispatch>,
    instruction: String,
    history: Vec<ChatMessage>,
    session_id: String,
    sessions: Arc<RwLock<HashMap<(String, String), Vec<ChatMessage>>>>,
    chat_store: Option<ChatSessionStore>,
    knowledge_store: Option<KnowledgeStore>,
    memory_store: Option<MemoryStore>,
    skill_registry: SkillRegistry,
    attached_context: Vec<AttachedContext>,
) {
    let operator = {
        let state = handle.state.lock().await;
        state.operator.clone()
    };
    let run_id = {
        let state = handle.state.lock().await;
        state.run_id.clone()
    };
    // 与 start 的预检口径一致：档位上限、模型真实窗口、输出预留三者取小，
    // 再扣掉固定安全余量，得到本轮可用的输入预算。
    let effective_input_tokens =
        effective_input_budget(tier, context_window_tokens, output_reserve_tokens);
    let (mut system, forced_plan) =
        build_system_prompt(core.as_ref(), &operator, &instruction).await;
    // 界面聚焦对象放在系统提示最前面：system 每轮只装配一次、跨轮复用，天然只拼一次；
    // 不进 instruction 与 messages，避免污染历史与自动蒸馏 transcript。
    if !attached_context.is_empty() {
        system.insert_str(0, &render_attached_context(&attached_context));
        info!(%run_id, count = attached_context.len(), "AI run 注入用户聚焦上下文");
    }
    // 按需注入领域手册：只挑与当前指令最相关的 1-2 篇。
    // 手册与系统规则冲突时以系统规则为准，渲染函数里已写死该声明。
    let skill_platform = skill::detect_platform(&instruction);
    let picked_skills =
        skill_registry.search(&instruction, skill_platform, MAX_INJECTED_SKILLS).await;
    if !picked_skills.is_empty() {
        system.push_str(&skill_registry.render_for_prompt(&picked_skills));
        info!(
            %run_id,
            count = picked_skills.len(),
            platform = skill_platform,
            "AI run 注入领域手册"
        );
    }
    // 只注入与当前指令相关的条目；检索失败不影响本轮执行。
    if let Some(store) = knowledge_store.as_ref() {
        match store.search(&instruction, MAX_INJECTED_KNOWLEDGE).await {
            Ok(entries) => system.push_str(&knowledge::render_for_prompt(&entries)),
            Err(error) => warn!(%error, "知识库检索失败，本轮不注入知识"),
        }
    }

    let mut messages = history;
    // 记录本轮起始位置：自动蒸馏只看本轮，不重复处理历史消息。
    let round_start = messages.len();
    messages.push(ChatMessage::user_text(instruction.clone()));

    let tool_scope = derive_tool_scope(&attached_context, &instruction);
    let loop_config = LoopConfig {
        max_rounds: config.max_tool_rounds,
        max_context_tokens: config.max_context_tokens,
        max_run_tokens: config.max_run_tokens,
        tier,
        context_window_tokens,
        output_reserve_tokens,
        cost_limit_usd,
        pricing,
        keep_messages: config.context_keep_messages,
        inline_limit_bytes: config.inline_limit_bytes,
        result_page_bytes: config.result_page_bytes,
        // 视觉能力由协议矩阵决定；OpenAI 兼容网关默认关闭，避免被拒。
        vision: provider.capabilities().vision,
        run_id: run_id.clone(),
        memory: memory_store,
        tool_scope,
    };
    let timeout = Duration::from_secs(config.run_timeout_sec);
    let outcome = tokio::time::timeout(
        timeout,
        run_loop(
            &provider,
            &model,
            core.as_ref(),
            &system,
            &mut messages,
            &loop_config,
            instruction_requires_tool(&instruction),
            forced_plan.as_deref(),
            &handle,
            &operator,
        ),
    )
    .await;

    // run_loop 现在借用消息表：失败或超时也能保留已经产生的部分对话。
    let (status, output, error, stop_reason, usage) = match outcome {
        Ok(Ok(result)) => {
            let LoopOutcome { text, usage: turn_usage, stop_reason } = result;
            let estimated_cost_usd = ai_core::budget::TokenUsage::from(turn_usage)
                .estimate_cost(pricing)
                .total_cost_usd();
            info!(
                run_id = %run_id,
                provider = %provider_name,
                model = %model,
                text_chars = text.chars().count(),
                stop_reason = stop_reason.as_str(),
                input_tokens = turn_usage.input_tokens,
                output_tokens = turn_usage.output_tokens,
                cached_input_tokens = turn_usage.cached_input_tokens,
                estimated_cost_usd,
                "AI run 完成"
            );
            (
                RunStatus::Completed,
                text,
                None,
                Some(stop_reason),
                UsageSummary {
                    tier: tier.as_str().to_owned(),
                    effective_input_tokens,
                    input_tokens: turn_usage.input_tokens,
                    output_tokens: turn_usage.output_tokens,
                    cached_input_tokens: turn_usage.cached_input_tokens,
                    estimated_cost_usd,
                },
            )
        }
        Ok(Err(error)) => {
            let stop_reason = error.stop_reason();
            let status = match stop_reason {
                StopReason::Cancelled => RunStatus::Cancelled,
                _ => RunStatus::Failed,
            };
            warn!(run_id = %run_id, reason = stop_reason.as_str(), %error, "AI run 提前结束");
            // 落库与前端展示都用中文说明：账号池耗尽、鉴权、限流这类病因，
            // 原始英文错误对操作员没有指导意义。原始错误已经在上面的 warn 里留痕。
            (
                status,
                String::new(),
                Some(error.operator_message()),
                Some(stop_reason),
                UsageSummary {
                    tier: tier.as_str().to_owned(),
                    effective_input_tokens,
                    ..Default::default()
                },
            )
        }
        Err(_) => (
            RunStatus::Failed,
            String::new(),
            Some(format!("run 超过 {} 秒未完成", config.run_timeout_sec)),
            Some(StopReason::MaxWallclock),
            UsageSummary {
                tier: tier.as_str().to_owned(),
                effective_input_tokens,
                ..Default::default()
            },
        ),
    };
    let final_messages = messages;

    // 成功回合记做法，失败回合记教训；纯聊天或没调用过工具的回合都没有可复用经验。
    let auto_distill_input = auto_distill_mode(status, config.auto_distill).and_then(|mode| {
        let round = final_messages.get(round_start..).unwrap_or(&final_messages);
        if !has_tool_use(round) {
            return None;
        }
        let mut transcript = render_transcript(round, MAX_DISTILL_TRANSCRIPT_CHARS);
        if mode == DistillMode::Failure
            && let Some(reason) = error.as_deref()
        {
            transcript = format!("本轮失败原因：{reason}\n\n{transcript}");
        }
        Some((session_id.clone(), transcript, mode))
    });

    if !final_messages.is_empty() {
        remember_session(&sessions, chat_store.as_ref(), &operator, session_id, final_messages)
            .await;
    }

    // 后台蒸馏不阻塞 Done 事件：先让操作员看到本轮结果，再慢慢沉淀知识。
    if let Some((id, transcript, mode)) = auto_distill_input
        && let Some(store) = knowledge_store.clone()
    {
        let provider = Arc::clone(&provider);
        let model = model.clone();
        let operator = operator.clone();
        let run_id = run_id.clone();
        tokio::spawn(async move {
            distill_round_in_background(
                provider, model, id, operator, run_id, store, transcript, mode,
            )
            .await;
        });
    }

    {
        let mut state = handle.state.lock().await;
        state.status = match transition(state.status, status) {
            Ok(next) => next,
            Err(error) => {
                warn!(run_id = %run_id, %error, "终态跃迁被拒绝，强制写入终态");
                status
            }
        };
        state.output = output.clone();
        state.error = error.clone();
        state.stop_reason = stop_reason;
        state.usage = usage.clone();
        state.updated_at_ms = time::now_ms();
        let record = handle.to_record(&state);
        drop(state);
        handle.save_record(record).await;
    }
    handle.emit(RunEventBody::Status { status }).await;
    if let Some(message) = error {
        handle.emit(RunEventBody::Error { code: error_code(status).to_owned(), message }).await;
    }
    handle.emit(RunEventBody::Done { status, output, stop_reason, usage }).await;
    // Done 之后冲刷：客户端收到终态事件即可立刻从数据库补拉。
    handle.flush_events().await;
}

/// 失败事件的稳定错误码。
fn error_code(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Cancelled => "CANCELLED",
        RunStatus::Failed => "RUN_FAILED",
        _ => "RUN_ENDED",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::prompt_assembly::{
        build_deregister_plan, force_lesson, trim_session_messages, wants_batch_deregister,
    };
    use super::*;
    use crate::ai::types::{ChatRole, MessageBlock};
    use crate::database::Database;

    /// 取消必须唤醒正在等待的调用方，且「先查标志、再挂起等待」的窗口不能丢通知。
    #[tokio::test]
    async fn cancel_wakes_waiter_without_losing_notification() {
        let handle = Arc::new(RunHandle::for_test("run-cancel", "alice"));
        let waiter = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move { handle.cancelled().await }
        });
        // 让等待方先跑一步，落在「已建好 notified、还没真正挂起」的位置附近。
        tokio::task::yield_now().await;
        handle.cancel();
        tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .expect("取消后等待方应立即返回")
            .expect("等待任务不应 panic");
        assert!(handle.is_cancelled());
    }

    /// 已经取消之后再调用 cancelled() 也要立刻返回，不能永久挂起。
    #[tokio::test]
    async fn cancelled_returns_immediately_when_already_cancelled() {
        let handle = RunHandle::for_test("run-cancel-late", "alice");
        handle.cancel();
        tokio::time::timeout(Duration::from_millis(200), handle.cancelled())
            .await
            .expect("已取消时不应等待超时");
    }

    /// 凭证文件三种写法都要能解析，注释与空行不能当成 key。
    #[test]
    fn credential_file_accepts_bare_and_key_value_forms() {
        assert_eq!(parse_credential_file("sk-abc\n"), Some("sk-abc".to_owned()));
        assert_eq!(
            parse_credential_file("# 注释\n\nRC_AI_KEY=\"sk-quoted\"\n"),
            Some("sk-quoted".to_owned())
        );
        assert_eq!(
            parse_credential_file("export RC_AI_KEY='sk-exported'\n"),
            Some("sk-exported".to_owned())
        );
        assert_eq!(parse_credential_file("   \n# only comments\n"), None);
    }

    /// 环境变量为空时回退到凭证文件；环境变量有值时优先用环境变量。
    #[test]
    fn api_key_resolution_prefers_env_then_file() {
        let path = std::env::temp_dir().join(format!("rc-ai-key-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&path, "sk-from-file\n").expect("应能写临时凭证文件");
        let path_text = path.to_str().expect("临时路径应为 UTF-8").to_owned();

        temp_env::with_var_unset("RC_AI_TEST_FILE_KEY", || {
            let key = resolve_api_key("RC_AI_TEST_FILE_KEY", None, &path_text, &[])
                .expect("读取凭证文件应成功");
            assert_eq!(key.as_deref(), Some("sk-from-file"));
        });
        temp_env::with_var("RC_AI_TEST_FILE_KEY", Some("sk-from-env"), || {
            let key = resolve_api_key("RC_AI_TEST_FILE_KEY", None, &path_text, &[])
                .expect("环境变量路径应成功");
            assert_eq!(key.as_deref(), Some("sk-from-env"));
        });

        let _ = std::fs::remove_file(&path);
    }

    /// 设置页保存的明文密钥优先于凭证文件，但仍低于非空环境变量。
    #[test]
    fn db_secret_overrides_file_but_not_env() {
        let path = std::env::temp_dir().join(format!("rc-ai-key-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&path, "sk-from-file\n").expect("应能写临时凭证文件");
        let path_text = path.to_str().expect("临时路径应为 UTF-8").to_owned();

        temp_env::with_var_unset("RC_AI_TEST_DB_KEY", || {
            let key = resolve_api_key("RC_AI_TEST_DB_KEY", Some("sk-from-db"), &path_text, &[])
                .expect("设置页密钥应生效");
            assert_eq!(key.as_deref(), Some("sk-from-db"));
        });
        temp_env::with_var("RC_AI_TEST_DB_KEY", Some("sk-from-env"), || {
            let key = resolve_api_key("RC_AI_TEST_DB_KEY", Some("sk-from-db"), &path_text, &[])
                .expect("环境变量应优先");
            assert_eq!(key.as_deref(), Some("sk-from-env"));
        });

        // 空白密钥等同未配置，继续回落到凭证文件。
        temp_env::with_var_unset("RC_AI_TEST_DB_KEY", || {
            let key = resolve_api_key("RC_AI_TEST_DB_KEY", Some("   "), &path_text, &[])
                .expect("空白密钥应回落到文件");
            assert_eq!(key.as_deref(), Some("sk-from-file"));
        });

        let _ = std::fs::remove_file(&path);
    }

    /// 读取失败只报路径，不得把文件内容或密钥带进错误。
    #[test]
    fn missing_credential_file_reports_path_only() {
        let path = std::env::temp_dir().join("rc-ai-key-does-not-exist.txt");
        let error = resolve_api_key("RC_AI_TEST_MISSING_KEY", None, path.to_str().unwrap(), &[])
            .expect_err("文件不存在应失败");
        assert!(error.contains("rc-ai-key-does-not-exist.txt"));
        assert!(!error.contains("sk-"));
    }

    /// 相对凭证路径在 cwd 找不到时，要能落到调用方给的 profile 目录。
    ///
    /// 复现场景：双击 exe 时 cwd 是 exe 目录，profile 在仓库根，
    /// `ApiKeyFile = "profiles/rc_ai_key.txt"` 只有从仓库根才能命中。
    #[test]
    fn relative_credential_file_falls_back_to_profile_base_dir() {
        let root = std::env::temp_dir().join(format!("rc-ai-base-{}", uuid::Uuid::new_v4()));
        let key_dir = root.join("profiles");
        std::fs::create_dir_all(&key_dir).expect("应能创建临时目录");
        let key_path = key_dir.join("rc_ai_key.txt");
        std::fs::write(&key_path, "sk-from-profile-dir\n").expect("应能写临时凭证文件");

        temp_env::with_var_unset("RC_AI_TEST_BASE_KEY", || {
            let key = resolve_api_key(
                "RC_AI_TEST_BASE_KEY",
                None,
                "profiles/rc_ai_key.txt",
                std::slice::from_ref(&root),
            )
            .expect("按基准目录应能读到凭证文件");
            assert_eq!(key.as_deref(), Some("sk-from-profile-dir"));
        });

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 绝对路径不受基准目录影响，仍然直接读取。
    #[test]
    fn absolute_credential_file_ignores_base_dirs() {
        let path = std::env::temp_dir().join(format!("rc-ai-abs-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&path, "sk-absolute\n").expect("应能写临时凭证文件");
        let other = std::env::temp_dir().join("rc-ai-bogus-base");

        temp_env::with_var_unset("RC_AI_TEST_ABS_KEY", || {
            let key = resolve_api_key("RC_AI_TEST_ABS_KEY", None, path.to_str().unwrap(), &[other])
                .expect("绝对路径应直接读取");
            assert_eq!(key.as_deref(), Some("sk-absolute"));
        });

        let _ = std::fs::remove_file(&path);
    }

    /// 基准目录为空时保持旧行为：相对路径仍按 cwd 解析。
    #[test]
    fn relative_credential_file_without_base_dir_keeps_cwd_behavior() {
        let candidates = credential_path_candidates("profiles/rc_ai_key.txt", &[]);
        assert_eq!(candidates, vec![std::path::PathBuf::from("profiles/rc_ai_key.txt")]);
    }

    /// 只有发生过工具调用的回合才值得自动蒸馏；纯聊天必须跳过。
    #[test]
    fn only_tool_rounds_are_distilled() {
        let plain = vec![
            ChatMessage::user_text("你好"),
            ChatMessage::assistant_text("你好，有什么可以帮你？"),
        ];
        assert!(!has_tool_use(&plain));

        let with_tool = vec![ChatMessage {
            role: ChatRole::Assistant,
            blocks: vec![MessageBlock::ToolUse {
                id: "call-1".to_owned(),
                name: "agent_exec".to_owned(),
                input: json!({ "AgentID": "abc" }),
            }],
        }];
        assert!(has_tool_use(&with_tool));
    }

    /// 明确的批量清理指令要能被识别，带否定词的不能误触发。
    #[test]
    fn explicit_batch_deregister_is_detected() {
        assert!(wants_batch_deregister("14 个均为非活跃会话把它去掉"));
        assert!(wants_batch_deregister("清理所有离线 agent"));
        assert!(!wants_batch_deregister("不要删除非活跃会话"));
        assert!(!wants_batch_deregister("列出所有 agent"));
    }

    /// 强制计划必须覆盖每个离线 agent，并把十进制字符串转成数字。
    #[test]
    fn plan_targets_every_offline_agent_with_numeric_id() {
        let value = json!([
            {"AgentID": 3381883385_u64, "Active": false},
            {"AgentID": "1234", "Active": true},
            {"AgentID": "4321", "Active": false}
        ]);
        let plan = build_deregister_plan(&value);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].input["mode"], json!("deregister"));
        assert_eq!(plan[1].input["agent"], json!(4321));
    }

    /// 动作词决定是否强制模型首轮调用工具；寒暄不强制。
    #[test]
    fn tool_use_is_forced_only_for_actions() {
        assert!(instruction_requires_tool("把非活跃会话去掉"));
        assert!(instruction_requires_tool("在 agent 上执行 whoami"));
        assert!(!instruction_requires_tool("你好"));
    }
    /// 只有成功与失败回合进入蒸馏；取消和运行中都不蒸馏。
    #[test]
    fn auto_distill_covers_done_and_failed_only() {
        assert_eq!(auto_distill_mode(RunStatus::Completed, true), Some(DistillMode::Success));
        assert_eq!(auto_distill_mode(RunStatus::Failed, true), Some(DistillMode::Failure));
        assert_eq!(auto_distill_mode(RunStatus::Cancelled, true), None);
        assert_eq!(auto_distill_mode(RunStatus::Completed, false), None);
    }

    /// 失败回合即使模型返回 fact，也必须落成 lesson。
    #[test]
    fn failure_candidates_are_forced_to_lesson() {
        let candidates = vec![NewKnowledge {
            kind: "fact".to_owned(),
            title: "50000 端口被占用导致监听启动失败".to_owned(),
            content: "监听器启动时报端口占用，释放端口后恢复。".to_owned(),
            tags: "listener".to_owned(),
        }];
        let lessons = force_lesson(candidates, DistillMode::Failure);
        assert_eq!(lessons[0].kind, "lesson");
        assert_eq!(lessons[0].title, "50000 端口被占用导致监听启动失败");
    }

    /// 落盘的历史必须能被运行时读回；这是“重启后模型还记得”的关键路径。
    #[tokio::test]
    async fn persisted_history_is_loaded_after_restart() {
        let database = Database::connect_in_memory().await.expect("内存数据库应可用");
        let store = ChatSessionStore::new(database.pool().clone());
        let session_id = "session-persist-test";
        let messages = vec![
            ChatMessage::user_text("上一轮的问题"),
            ChatMessage::assistant_text("上一轮的回答"),
        ];
        store.save("alice", session_id, &messages).await.expect("保存应成功");

        // 新运行时模拟进程重启：内存缓存为空，只能从数据库恢复。
        let runtime = AiRuntime::disabled().with_database(&database);
        let loaded = runtime.load_history("alice", session_id).await;

        assert_eq!(loaded.len(), 2);
        assert!(matches!(
            loaded[1].blocks[0],
            crate::ai::types::MessageBlock::Text(ref text) if text == "上一轮的回答"
        ));
    }

    /// 会话历史按操作员隔离：同一个 ID 对别人等价于不存在（蒸馏走同一路径）。
    #[tokio::test]
    async fn load_history_is_scoped_by_operator() {
        let database = Database::connect_in_memory().await.expect("内存数据库应可用");
        let store = ChatSessionStore::new(database.pool().clone());
        store
            .save("alice", "session-scope", &[ChatMessage::user_text("机密")])
            .await
            .expect("保存应成功");

        let runtime = AiRuntime::disabled().with_database(&database);
        assert_eq!(runtime.load_history("alice", "session-scope").await.len(), 1);
        assert!(runtime.load_history("bob", "session-scope").await.is_empty());
    }

    /// 快照与事件流只对发起者开放；其他操作员拿到 Forbidden。
    #[tokio::test]
    async fn run_snapshot_and_events_are_owner_only() {
        let runtime = AiRuntime::disabled();
        let handle = Arc::new(RunHandle::new(
            RunState {
                run_id: "run-owner".to_owned(),
                operator: "alice".to_owned(),
                session_id: "session-owner".to_owned(),
                instruction: "列出 agent".to_owned(),
                provider: "test".to_owned(),
                model: "test".to_owned(),
                status: RunStatus::Running,
                created_at_ms: 0,
                updated_at_ms: 0,
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            None,
        ));
        runtime.runs.write().await.insert("run-owner".to_owned(), handle);

        assert!(matches!(
            runtime.snapshot("run-owner", "bob", None).await,
            Err(AiRunError::Forbidden)
        ));
        assert!(runtime.snapshot("run-owner", "alice", None).await.is_ok());
        assert!(matches!(runtime.subscribe("run-owner", "bob").await, Err(AiRunError::Forbidden)));
        assert!(runtime.subscribe("run-owner", "alice").await.is_ok());
    }

    /// 事件环超出容量后必须暴露水位；游标落在水位之前时请求 resync。
    #[tokio::test]
    async fn event_ring_waterline_and_backfill_are_monotonic() {
        let handle = Arc::new(RunHandle::new(
            RunState {
                run_id: "run-waterline".to_owned(),
                operator: "alice".to_owned(),
                session_id: "session-waterline".to_owned(),
                instruction: "压力测试".to_owned(),
                provider: "test".to_owned(),
                model: "test".to_owned(),
                status: RunStatus::Running,
                created_at_ms: 0,
                updated_at_ms: 0,
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            None,
        ));

        for index in 0..(MAX_RUN_EVENTS + 5) {
            handle.emit(RunEventBody::TextDelta { text: index.to_string() }).await;
        }

        let snapshot = handle.snapshot(None).await;
        assert_eq!(snapshot.events.len(), MAX_RUN_EVENTS);
        assert_eq!(snapshot.events_min_seq, 5);
        assert_eq!(snapshot.events.first().map(|event| event.seq), Some(5));
        assert!(
            snapshot.events.windows(2).all(|pair| pair[0].seq < pair[1].seq),
            "事件序号必须严格递增"
        );

        // 没有数据库可补拉：从头回放与旧游标都必须 resync。
        let (_, _, expired) = handle.backfill_after("alice", None).await.expect("归属校验应通过");
        assert!(expired, "内存已淘汰但无数据库，必须 resync");
        let (_, _, expired) =
            handle.backfill_after("alice", Some(0)).await.expect("归属校验应通过");
        assert!(expired, "游标 0 落在水位之前，必须 resync");

        // 游标仍在水位之内时正常补拉，不触发 resync。
        let (_, events, expired) =
            handle.backfill_after("alice", Some(10)).await.expect("归属校验应通过");
        assert!(!expired);
        assert_eq!(events.first().map(|event| event.seq), Some(11));
        assert_eq!(events.last().map(|event| event.seq), Some(504));
    }

    /// 预算摘要默认值必须是全 0，供历史 run 从数据库重建时回落。
    #[test]
    fn usage_summary_default_is_all_zero() {
        let usage = UsageSummary::default();
        assert_eq!(usage.tier, "");
        assert_eq!(usage.effective_input_tokens, 0);
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.output_tokens, 0);
        assert_eq!(usage.cached_input_tokens, 0);
        assert!(usage.estimated_cost_usd.abs() < f64::EPSILON);
    }

    /// 新增的预算错误必须带可读中文，且把关键字段带进消息里。
    #[test]
    fn new_budget_errors_have_readable_messages() {
        assert!(AiRunError::InvalidTier("huge".to_owned()).to_string().contains("huge"));
        assert!(
            AiRunError::BudgetPreExceeded { estimated: 10, budget: 8 }.to_string().contains("10")
        );
        assert!(
            AiRunError::BudgetPreExceeded { estimated: 10, budget: 8 }.to_string().contains("8")
        );
    }

    /// 事件合批落库后序号与内存一致；收尾冲刷能立刻从数据库读回终态事件。
    #[tokio::test]
    async fn event_persister_batches_in_order_and_flushes_before_return() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());
        let handle = Arc::new(RunHandle::new(
            RunState {
                run_id: "run-persist".to_owned(),
                operator: "alice".to_owned(),
                session_id: "session-persist".to_owned(),
                instruction: "落库测试".to_owned(),
                provider: "test".to_owned(),
                model: "test".to_owned(),
                status: RunStatus::Running,
                created_at_ms: 0,
                updated_at_ms: 0,
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            Some(store.clone()),
        ));

        for index in 0..10_u64 {
            handle.emit(RunEventBody::TextDelta { text: index.to_string() }).await;
        }
        handle.flush_events().await;

        let rows = store.load_events("run-persist", None).await.expect("读取应成功");
        let seqs: Vec<u64> = rows.iter().map(|row| row.seq).collect();
        assert_eq!(seqs, (0..10_u64).collect::<Vec<_>>(), "合批落库不得丢事件或乱序");

        // 收尾：先落状态行再冲刷，读库时应包含最后一条 status 事件。
        handle.finish_without_loop(RunStatus::Cancelled, StopReason::Cancelled).await;
        let rows = store.load_events("run-persist", None).await.expect("读取应成功");
        assert_eq!(rows.len(), 11, "终态事件必须在返回前落库");
        let last: RunEventBody =
            serde_json::from_str(&rows.last().expect("至少一条事件").body_json)
                .expect("事件正文应为合法 JSON");
        assert!(matches!(last, RunEventBody::Status { .. }), "最后一条应为状态事件");
    }

    /// 内存环淘汰后立刻补拉：`backfill_after` 读库前先冲刷在途批次，补出完整无空洞序列。
    #[tokio::test]
    async fn backfill_after_flushes_pending_events_before_db_read() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());
        let handle = Arc::new(RunHandle::new(
            RunState {
                run_id: "run-backfill-flush".to_owned(),
                operator: "alice".to_owned(),
                session_id: "session-bf".to_owned(),
                instruction: "补拉冲刷".to_owned(),
                provider: "test".to_owned(),
                model: "test".to_owned(),
                status: RunStatus::Running,
                created_at_ms: 0,
                updated_at_ms: 0,
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            Some(store),
        ));

        let total = MAX_RUN_EVENTS + 10;
        for index in 0..total {
            handle.emit(RunEventBody::TextDelta { text: index.to_string() }).await;
        }
        // 不手工调用 flush_events，直接补拉：应自动先 flush 再从 SQLite 补齐全部序号。
        let (_, events, expired) = handle.backfill_after("alice", None).await.expect("补拉应成功");
        assert!(!expired, "读库前已先冲刷在途批次，不应出现虚假空洞");
        assert_eq!(events.len(), total);
        assert_eq!(events.first().map(|e| e.seq), Some(0));
        assert_eq!(events.last().map(|e| e.seq), Some((total - 1) as u64));
    }

    /// 裁剪上限落在 ToolResult 或 Assistant 上时，必须回退到该轮的 User 起点，
    /// 既不切出孤儿 ToolResult，也不让 Anthropic 收到 Assistant 开头的历史。
    #[test]
    fn trim_session_messages_backs_off_to_user_boundary() {
        let messages = vec![
            ChatMessage::user_text("检查主机"),
            ChatMessage {
                role: ChatRole::Assistant,
                blocks: vec![MessageBlock::ToolUse {
                    id: "call-1".to_owned(),
                    name: "remote_list".to_owned(),
                    input: json!({}),
                }],
            },
            ChatMessage::tool_result("call-1", "ok", false),
            ChatMessage::assistant_text("已完成"),
        ];
        // max_messages=2 会让裸切点落到索引 2（ToolResult），必须回退到索引 0（User）。
        let trimmed = trim_session_messages(messages, 2);
        assert_eq!(trimmed.len(), 4);
        assert!(
            context_bridge::is_valid_history_start(&trimmed[0]),
            "裁剪后首条必须是普通 User 起点"
        );
    }

    /// 取消或超时导致末尾留下未应答或只应答一半的 ToolUse 批次时，必须整批剥离，避免后续会话永久 400。
    #[test]
    fn strip_trailing_unpaired_tools_removes_incomplete_batches_and_keeps_complete_ones() {
        let two_calls = ChatMessage {
            role: ChatRole::Assistant,
            blocks: vec![
                MessageBlock::ToolUse {
                    id: "c1".to_owned(),
                    name: "agent_exec".to_owned(),
                    input: json!({}),
                },
                MessageBlock::ToolUse {
                    id: "c2".to_owned(),
                    name: "agent_exec".to_owned(),
                    input: json!({}),
                },
            ],
        };

        // 情况 1：一个结果都没回来就取消。
        let no_results =
            trim_session_messages(vec![ChatMessage::user_text("q"), two_calls.clone()], 10);
        assert_eq!(no_results.len(), 1);
        assert_eq!(no_results[0].role, ChatRole::User);

        // 情况 2：只回填了 c1、c2 未完成就中断。
        let partial_results = trim_session_messages(
            vec![
                ChatMessage::user_text("q"),
                two_calls.clone(),
                ChatMessage::tool_result("c1", "r1", false),
            ],
            10,
        );
        assert_eq!(partial_results.len(), 1);

        // 情况 3：c1 与 c2 均已回填，完整配对必须保留。
        let complete = trim_session_messages(
            vec![
                ChatMessage::user_text("q"),
                two_calls,
                ChatMessage::tool_result("c1", "r1", false),
                ChatMessage::tool_result("c2", "r2", false),
            ],
            10,
        );
        assert_eq!(complete.len(), 4);
    }

    /// 仅保存预算而无供应商时，即使环境变量存在 RC_AI_API_KEY 也不得合成空 base_url 供应商导致启动崩溃。
    #[test]
    fn empty_providers_with_api_key_env_starts_in_disabled_state() {
        let profile = Profile {
            ai: Some(AiConfig::from_providers(Vec::new(), String::new())),
            ..Profile::default()
        };

        temp_env::with_var("RC_AI_API_KEY", Some("sk-dummy-key-for-test"), || {
            let runtime = AiRuntime::from_profile(&profile)
                .expect("空供应商配置不应因 RC_AI_API_KEY 触发空 base_url 启动失败");
            let status = runtime.status_view();
            assert!(!status.available, "无供应商时 AI 应处于未启用态");
            assert!(status.providers.is_empty(), "不应合成幽灵 default 供应商");
            assert!(runtime.disabled_reason.is_some(), "未启用态应给出可读提示");
        });
    }
}
