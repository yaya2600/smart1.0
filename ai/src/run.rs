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

mod credentials;
mod event_sink;
mod prompt_assembly;
mod run_handle;
mod types;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ai_core::budget::{BudgetTier, DEFAULT_RESERVE_OUTPUT_TOKENS, Pricing, effective_input_budget};
use red_cell_common::config::{AiConfig, AiProviderConfig, Profile};
use serde_json::Value;
use tokio::sync::{RwLock, broadcast, watch};
use tracing::{info, warn};

use self::credentials::resolve_api_key;
#[cfg(test)]
use self::credentials::{credential_path_candidates, parse_credential_file};
pub use self::event_sink::EventStreamState;
use self::event_sink::spawn_periodic_event_pruner;
use self::prompt_assembly::{
    DISTILL_SYSTEM_PROMPT, DistillMode, MAX_DISTILL_TRANSCRIPT_CHARS, auto_distill_mode,
    build_system_prompt, derive_tool_scope, distill_round_in_background, has_tool_use,
    instruction_requires_tool, remember_session, render_attached_context, render_transcript,
};
pub use self::run_handle::RunHandle;

pub use self::types::{
    AiProviderStatus, AiRunError, AiStatusView, AttachedContext, MAX_RUN_EVENTS, RunEvent,
    RunEventBody, RunSnapshot, RunState, StartRequestOptions, ToolClaim, UsageSummary,
};
use self::types::{EVENT_CHANNEL_CAPACITY, MAX_RETAINED_RUNS};
use crate::agent_loop::{LoopConfig, LoopError, LoopOutcome, run_loop};
use crate::chat_store::ChatSessionStore;
use crate::context_bridge;
use crate::knowledge::{
    self, DistillResult, KnowledgeEntry, KnowledgeStore, MAX_INJECTED_KNOWLEDGE, NewKnowledge,
};
use crate::memory::{MemoryEntry, MemoryScope, MemorySource, MemoryStore, MemoryTrust, NewMemory};
use crate::provider::{ProviderCapabilities, ProviderClient, ProviderConfig, ProviderKind};
use crate::run_store::{RunRecord, RunStore, ToolCallRecord};
use crate::skill::{
    self, MAX_INJECTED_SKILLS, SkillError, SkillListing, SkillRegistry, SkillWriteOutcome,
};
pub use crate::state_machine::RunStatus;
use crate::state_machine::transition;
use crate::stop_reason::StopReason;
use crate::time;
use crate::tools::runtime::CoreDispatch;
use crate::types::ChatMessage;
use smartlink_database::TeamserverError;
use smartlink_shutdown::ShutdownController;

/// 后台任务追踪器：登记 `drive`、自动蒸馏与启动扫描等长生命周期任务的
/// `JoinHandle`，运行时释放时统一中止，避免任务游离到进程结束。
#[derive(Clone, Default)]
struct BackgroundTasks {
    /// 已登记的任务句柄；尽量在当前任务的 `spawn` 处顺带清理已结束条目。
    handles: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl BackgroundTasks {
    /// 在当前 Tokio 运行时上启动任务并登记句柄；无运行时（同步测试）时静默跳过。
    fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let handle = runtime.spawn(future);
        let mut handles = self.handles.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        handles.retain(|handle| !handle.is_finished());
        handles.push(handle);
    }

    /// 中止全部已登记的任务。
    fn shutdown(&self) {
        let handles = {
            let mut handles = self.handles.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *handles)
        };
        for handle in handles {
            handle.abort();
        }
    }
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

/// 可热重载的运行时配置快照：供应商目录、默认项与预算参数。
///
/// 由 `std::sync::RwLock` 保护，只做纯内存读/替换且不跨 `.await`；
/// 正在进行的 run 已各自克隆了 `Arc<ProviderClient>` 与 `AiConfig`，
/// 热重载时不会打断在途请求，下一轮新 run 即刻生效。
struct RuntimeConfig {
    /// 已加载的供应商；空表示未配置。
    providers: Vec<ProviderEntry>,
    /// 默认供应商 ID。
    default_provider: Option<String>,
    /// profile / 设置页合并后的配置。
    config: Option<AiConfig>,
    /// 整体不可用原因，供接口返回明确错误。
    disabled_reason: Option<String>,
}

impl RuntimeConfig {
    /// 构造禁用态快照。
    fn disabled() -> Self {
        Self {
            providers: Vec::new(),
            default_provider: None,
            config: None,
            disabled_reason: Some(DISABLED_REASON_NOT_CONFIGURED.to_owned()),
        }
    }

    /// 是否至少有一个可用供应商。
    fn available(&self) -> bool {
        self.providers.iter().any(|provider| provider.client.is_some())
    }
}

/// 解析好的供应商调用参数（一次读锁内提取，避免锁跨 await）。
struct ResolvedProvider {
    /// 已构造好的 HTTP 客户端。
    client: Arc<ProviderClient>,
    /// 供应商 ID。
    provider_id: String,
    /// 最终选定的模型名。
    model_name: String,
    /// 协议能力矩阵。
    capabilities: ProviderCapabilities,
    /// profile 覆盖的上下文窗口。
    context_window_tokens: Option<usize>,
    /// profile 覆盖的输出预留。
    output_reserve_tokens: Option<usize>,
    /// 输入 token 单价。
    input_price_per_million: Option<f64>,
    /// 输出 token 单价。
    output_price_per_million: Option<f64>,
    /// 缓存命中输入 token 单价。
    cached_input_price_per_million: Option<f64>,
}

/// 内置 AI 运行时：供应商目录、run 表、会话表。
pub struct AiRuntime {
    /// 可热重载的配置与供应商池。
    runtime: std::sync::RwLock<RuntimeConfig>,
    /// 相对 `ApiKeyFile` 的基准目录列表；热重载时沿用启动期目录。
    base_dirs: Vec<std::path::PathBuf>,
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
    /// 运行时级停机通知：释放时广播，drive 与自动蒸馏据此提前收尾。
    shutdown: ShutdownController,
    /// 运行时启动的后台任务追踪器，释放在即统一中止。
    tasks: BackgroundTasks,
}

impl Drop for AiRuntime {
    fn drop(&mut self) {
        // 先广播停机让正在收尾的 drive 走取消路径，再中止仍未结束的后台任务。
        self.shutdown();
    }
}

impl AiRuntime {
    /// 显式触发运行时停机：通知活跃 run 取消并中止后台扫描/蒸馏任务。
    ///
    /// 幂等；Core 优雅关机与 Drop 都走这里。
    pub fn shutdown(&self) {
        self.shutdown.initiate();
        self.tasks.shutdown();
    }
}

impl std::fmt::Debug for AiRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.runtime.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        formatter
            .debug_struct("AiRuntime")
            .field("available", &guard.available())
            .field("providers", &guard.providers.len())
            .field("disabled_reason", &guard.disabled_reason)
            .finish_non_exhaustive()
    }
}

/// 未配置模型服务时的统一提示；界面「系统设置 · 模型服务」就是唯一入口。
const DISABLED_REASON_NOT_CONFIGURED: &str = "系统设置 · 模型服务未配置";

/// 按 [`AiConfig`]、基准目录与密钥覆盖表构造一份运行时配置快照。
///
/// 启动构造与运行期热重载共用同一套解析与校验逻辑，保证行为严格一致。
fn build_runtime_config(
    config: AiConfig,
    base_dirs: &[std::path::PathBuf],
    secret_override: Option<&HashMap<String, String>>,
) -> Result<RuntimeConfig, TeamserverError> {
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
        let kind = ProviderKind::parse(&spec.kind)
            .map_err(|error| TeamserverError::Internal(format!("Ai.Providers `{id}`：{error}")))?;
        // 密钥来源顺序：环境变量 → 设置页明文密钥 → 凭证文件。三者都没有
        // 时该供应商保持“已声明但不可用”，不影响其他供应商。
        let db_secret = secret_override.and_then(|map| map.get(&id)).map(String::as_str);
        let (client, unavailable_reason) =
            match resolve_api_key(&spec.api_key_env, db_secret, &spec.api_key_file, base_dirs) {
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

        let label =
            if spec.label.trim().is_empty() { id.clone() } else { spec.label.trim().to_owned() };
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

    Ok(RuntimeConfig { providers, default_provider, config: Some(config), disabled_reason })
}

impl AiRuntime {
    /// 构造禁用状态的运行时；测试与未配置 AI 的部署都走这里。
    pub fn disabled() -> Self {
        Self {
            runtime: std::sync::RwLock::new(RuntimeConfig::disabled()),
            base_dirs: Vec::new(),
            runs: RwLock::new(HashMap::new()),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            chat_store: None,
            knowledge_store: None,
            memory_store: None,
            run_store: None,
            skill_registry: SkillRegistry::empty(),
            _prune_stop_tx: None,
            shutdown: ShutdownController::new(),
            tasks: BackgroundTasks::default(),
        }
    }

    /// 绑定 teamserver 数据库，启用会话历史持久化。
    ///
    /// 不绑定也能工作，只是保持旧行为：重启后模型上下文丢失。生产路径在
    /// `ApiRuntime::from_profile_with_database` 里调用；单测与无库场景不调用。
    #[must_use]
    pub fn with_database(mut self, database: &smartlink_database::Database) -> Self {
        self.chat_store = Some(ChatSessionStore::new(database.pool().clone()));
        self.knowledge_store = Some(KnowledgeStore::new(database.pool().clone()));
        let memory_store = MemoryStore::new(database.pool().clone());
        self.memory_store = Some(memory_store.clone());
        self.skill_registry = SkillRegistry::load_default();
        let run_store = RunStore::new(database.pool().clone());
        // 启动扫描：进程重启前还在跑的 run 一律降级为 suspended。
        // 这里不重放任何工具调用，恢复动作留给 `.20` 的显式流程。
        let store = run_store.clone();
        self.tasks.spawn(async move {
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

        let runtime_config = build_runtime_config(config, &base_dirs, secret_override)?;

        Ok(Self {
            runtime: std::sync::RwLock::new(runtime_config),
            base_dirs,
            runs: RwLock::new(HashMap::new()),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            chat_store: None,
            knowledge_store: None,
            memory_store: None,
            run_store: None,
            skill_registry: SkillRegistry::load_default(),
            _prune_stop_tx: None,
            shutdown: ShutdownController::new(),
            tasks: BackgroundTasks::default(),
        })
    }

    /// 热重载 AI 供应商、密钥与预算配置，无需重启进程。
    ///
    /// 先完整构建并校验新配置，失败时保留原配置不变；成功后再原子切换内存快照。
    /// 已在运行中的 run 持有独立克隆的 `ProviderClient` 与 `AiConfig`，不受影响。
    ///
    /// # Errors
    ///
    /// 新配置里存在未知协议类型、非法 URL 或 `Required=true` 且无可用供应商时返回错误。
    pub fn reload(
        &self,
        config: AiConfig,
        secret_override: Option<&HashMap<String, String>>,
    ) -> Result<(), TeamserverError> {
        let next = build_runtime_config(config, &self.base_dirs, secret_override)?;
        let provider_count = next.providers.len();
        let available = next.available();
        let default_provider = next.default_provider.clone();
        {
            let mut guard = self.runtime.write().unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = next;
        }
        info!(
            providers = provider_count,
            available,
            default_provider = ?default_provider,
            "AI 运行时配置已热重载"
        );
        Ok(())
    }

    /// 解析供应商与模型：显式请求优先，其次 profile 默认值，最后回落到目录第一项。
    ///
    /// run 与蒸馏共用这一套规则，避免两个入口对同一个模型名给出不同结果。
    fn resolve_provider(
        &self,
        provider: Option<String>,
        model: Option<String>,
    ) -> Result<(AiConfig, ResolvedProvider), AiRunError> {
        let guard = self.runtime.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(config) = guard.config.clone() else {
            return Err(AiRunError::Disabled(DISABLED_REASON_NOT_CONFIGURED.to_owned()));
        };
        if guard.providers.is_empty() {
            return Err(AiRunError::Disabled(
                guard.disabled_reason.clone().unwrap_or_else(|| "AI 未启用".to_owned()),
            ));
        }

        let requested_provider = provider.as_deref().map(str::trim).filter(|id| !id.is_empty());
        let provider_id = match requested_provider {
            Some(id) => {
                if !guard.providers.iter().any(|entry| entry.id == id) {
                    return Err(AiRunError::UnknownProvider(id.to_owned()));
                }
                id.to_owned()
            }
            None => guard
                .default_provider
                .clone()
                .filter(|id| guard.providers.iter().any(|entry| entry.id == *id))
                .or_else(|| guard.providers.first().map(|entry| entry.id.clone()))
                .ok_or_else(|| AiRunError::Disabled("没有任何已配置的供应商".to_owned()))?,
        };
        let entry = guard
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
        Ok((
            config,
            ResolvedProvider {
                client,
                provider_id: entry.id.clone(),
                model_name,
                capabilities: entry.capabilities,
                context_window_tokens: entry.context_window_tokens,
                output_reserve_tokens: entry.output_reserve_tokens,
                input_price_per_million: entry.input_price_per_million,
                output_price_per_million: entry.output_price_per_million,
                cached_input_price_per_million: entry.cached_input_price_per_million,
            },
        ))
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

        let (_, resolved) = self.resolve_provider(provider, model)?;
        let (client, provider_name, model_name) =
            (resolved.client, resolved.provider_id, resolved.model_name);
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
        self.runtime.read().unwrap_or_else(|poisoned| poisoned.into_inner()).available()
    }

    /// 状态接口视图。
    pub fn status_view(&self) -> AiStatusView {
        let guard = self.runtime.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        AiStatusView {
            available: guard.available(),
            default_provider: guard.default_provider.clone(),
            providers: guard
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
            auto_distill: guard.config.as_ref().is_some_and(|config| config.auto_distill),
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
        if instruction.trim().is_empty() {
            return Err(AiRunError::Internal("instruction 不能为空".to_owned()));
        }

        // 供应商与模型：在同一次读锁内拿到配置快照与供应商条目，避免热重载中间态。
        let (config, resolved) = self.resolve_provider(options.provider, options.model)?;
        let (provider_client, provider_name, model_name) =
            (resolved.client, resolved.provider_id, resolved.model_name);

        // 预算档位：显式请求优先，其次系统设置里保存的 ContextTier；无法识别的档位回落到标准档。
        let tier = match options.tier {
            Some(tier) => tier,
            None => BudgetTier::parse(&config.context_tier).unwrap_or_else(|| {
                warn!(tier = %config.context_tier, "未知 ContextTier，回落到标准档");
                BudgetTier::Standard
            }),
        };

        // 真实窗口 = min(协议能力, 供应商覆盖值, 系统设置里的全局上限)，任何一层都不能被放大。
        let capability_window =
            usize::try_from(resolved.capabilities.max_context_tokens).unwrap_or(usize::MAX);
        let context_window_tokens = capability_window
            .min(resolved.context_window_tokens.unwrap_or(usize::MAX))
            .min(config.max_context_tokens);
        let output_reserve_tokens =
            resolved.output_reserve_tokens.unwrap_or(DEFAULT_RESERVE_OUTPUT_TOKENS);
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
        let pricing = if resolved.input_price_per_million.is_none()
            && resolved.output_price_per_million.is_none()
            && resolved.cached_input_price_per_million.is_none()
        {
            info!(provider = %provider_name, "供应商未配置单价，费用闸门不生效");
            Pricing::new(0.0, 0.0, 0.0)
        } else {
            Pricing::new(
                resolved.input_price_per_million.unwrap_or(0.0),
                resolved.output_price_per_million.unwrap_or(0.0),
                resolved.cached_input_price_per_million.unwrap_or(0.0),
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
        let shutdown = self.shutdown.clone();
        let tasks = self.tasks.clone();
        // 通过任务追踪器启动：run 任务句柄登记在运行时上，运行时释放时统一中止。
        self.tasks.spawn(async move {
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
                shutdown,
                tasks,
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
    shutdown: ShutdownController,
    tasks: BackgroundTasks,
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
    // 界面聚焦对象追加到动态尾段，绝不插在静态规则前面，以免每轮切换焦点击穿
    // 上游 Prompt 前缀缓存；不进 instruction 与 messages，避免污染历史与蒸馏。
    if !attached_context.is_empty() {
        system.push_str("\n\n");
        system.push_str(&render_attached_context(&attached_context));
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
    let outcome = tokio::select! {
        biased;
        // 运行时停机：主动取消当前 run，丢弃模型/工具 future 并走统一的终态收尾。
        () = shutdown.notified() => {
            handle.cancel();
            Ok(Err(LoopError::Cancelled))
        }
        outcome = tokio::time::timeout(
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
        ) => outcome,
    };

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
        let distill_shutdown = shutdown.clone();
        // 纳入运行时任务追踪：运行时释放时中止，且停机通知后不再等待上游返回。
        tasks.spawn(async move {
            tokio::select! {
                biased;
                () = distill_shutdown.notified() => {}
                () = distill_round_in_background(
                    provider, model, id, operator, run_id, store, transcript, mode,
                ) => {}
            }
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
mod tests;
