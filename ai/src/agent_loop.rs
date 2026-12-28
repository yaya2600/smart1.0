//! 模型循环：一轮轮调用 provider，执行工具，把结果回填给模型。
//!
//! 借鉴 claw-code 的 tool_use / tool_result 配对规则：模型返回的每个
//! `tool_use` 都必须在同一条用户消息里回填一个 `tool_result`，即使工具
//! 执行失败也要回填错误文本，否则下一轮请求会被上游拒绝。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::primitives::budget::{
    BudgetTier, DEFAULT_RESERVE_OUTPUT_TOKENS, NEAR_LIMIT_PERCENT, Pricing,
    STANDARD_CONTEXT_LIMIT_TOKENS, effective_input_budget,
};
use crate::primitives::loop_guard::{
    DEFAULT_MAX_REPEATED_CALLS, LoopGuard, LoopViolation, ProgressState, text_signature,
};
use crate::primitives::result_view::{ResultViewConfig, render as render_result_view};
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::McpHub;
use crate::memory::MemoryStore;
use crate::provider::{ProviderClient, ProviderError};
use crate::risk;
use crate::run::{RunHandle, ToolClaim};
use crate::stop_reason::StopReason;
use crate::tools::runtime::CoreDispatch;
use crate::tools::{self, ToolContext};
use crate::types::{
    AssistantTurn, ChatMessage, MessageBlock, TOOL_ERROR_CODE_TIMEOUT, ToolCall, ToolContent,
    ToolImage, ToolOutcome, content_to_json,
};
use crate::{context_bridge, results};

/// AI 运行期日志目标；统一用 `smartlink_ai` 便于按模块过滤。
const AI_LOG_TARGET: &str = "smartlink_ai";
/// 单轮连续只读工具调用的最大并发数，兼顾延迟与本地资源占用。
const MAX_CONCURRENT_READ_TOOLS: usize = 6;

/// 模型循环的可调参数。
///
/// 参数曾经以 13 个裸参数传入，新增能力时极易错位；这里收成结构体，
/// 调用点用字段名赋值，顺序不再重要。
#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// 最大模型轮次。
    pub max_rounds: u32,
    /// 单次 run 的上下文窗口（token）。
    pub max_context_tokens: usize,
    /// 单次 run 累计 token 上限。
    pub max_run_tokens: usize,
    /// 当前预算档位：标准 / 扩展 / 深读。
    ///
    /// 档位只决定输入上限这一个维度，真实窗口仍以 `context_window_tokens` 为准。
    pub tier: BudgetTier,
    /// 本次 run 的有效上下文窗口（token）。
    ///
    /// 调用方已与模型真实能力、服务端硬上限取过 min，这里不再放大。
    pub context_window_tokens: usize,
    /// 给模型输出预留的 token。
    pub output_reserve_tokens: usize,
    /// 单次 run 费用上限（美元）；`None` 表示不启用费用闸门。
    pub cost_limit_usd: Option<f64>,
    /// 每百万 token 单价（美元），用于费用闸门与最终成本统计。
    pub pricing: Pricing,
    /// 压缩后保留的近期消息条数。
    pub keep_messages: usize,
    /// 工具结果内联上限（字节）。
    pub inline_limit_bytes: usize,
    /// `result_read` 默认分页字节数。
    pub result_page_bytes: usize,
    /// 当前模型是否支持图片输入。
    ///
    /// 由 provider 能力矩阵决定：`false` 时 `screen_read` 不把图片塞进
    /// 上下文，改为存盘并返回路径，避免上游直接拒绝整个请求。
    pub vision: bool,
    /// run ID，用于结果库归属。
    pub run_id: String,
    /// 长期记忆库；未初始化时工具报 `MEMORY_UNAVAILABLE`。
    ///
    /// 由 run 启动时从服务端状态克隆进来，按 Arc 语义共享连接池。
    pub memory: Option<MemoryStore>,
    /// 本轮暴露给模型的工具裁剪域（WP-2.3）；默认全量。
    pub tool_scope: tools::ToolScope,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            max_rounds: 40,
            max_context_tokens: 100_000,
            max_run_tokens: 200_000,
            tier: BudgetTier::Standard,
            // 默认窗口取标准档上限，与 common 层的缺省档位保持同一口径。
            context_window_tokens: STANDARD_CONTEXT_LIMIT_TOKENS,
            output_reserve_tokens: DEFAULT_RESERVE_OUTPUT_TOKENS,
            cost_limit_usd: None,
            // 价格未知时显式填 0：宁可让费用闸门不生效，也不猜一个价格。
            pricing: Pricing::new(0.0, 0.0, 0.0),
            keep_messages: 4,
            inline_limit_bytes: 16 * 1024,
            result_page_bytes: 16 * 1024,
            // 默认按不支持视觉处理：宁可取不到图，也不要把图片发给
            // 明确不接受图片的上游，导致整轮请求失败。
            vision: false,
            run_id: String::new(),
            memory: None,
            tool_scope: tools::ToolScope::Full,
        }
    }
}

/// 组装一次模型循环使用的工具上下文。
///
/// 单独抽出来是为了让单测能注入一个已知的 `McpHub`，验证 `mcp__` 工具
/// 分发拿得到中枢；生产路径由调用方传入进程内共享实例。
fn build_tool_context<'a>(
    operator: &'a str,
    config: &'a LoopConfig,
    mcp: Option<Arc<McpHub>>,
) -> ToolContext<'a> {
    ToolContext::new(operator, config.result_page_bytes)
        .with_vision(config.vision)
        .with_memory(config.memory.as_ref(), &config.run_id)
        .with_mcp(mcp)
}

/// 循环终止原因。
#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    /// 用户取消。
    #[error("任务已取消")]
    Cancelled,
    /// 循环护栏触发（迭代上限 / 重复调用 / 中断）。
    #[error("循环护栏：{0}")]
    Guard(#[from] LoopViolation),
    /// 单次 run 的累计 token 预算用完。
    #[error("run token 预算已用完（上限 {limit}）")]
    TokenBudgetExceeded {
        /// 配置的累计上限。
        limit: usize,
    },
    /// 单次 run 的费用预算用完。
    #[error("run 费用预算已用完（已用 {used_usd:.4} 美元，上限 {limit_usd:.4} 美元）")]
    CostBudgetExceeded {
        /// 已产生的估算费用，单位美元。
        used_usd: f64,
        /// 配置的费用上限，单位美元。
        limit_usd: f64,
    },
    /// 压缩后上下文仍然放不下。
    #[error("上下文超出窗口（估算 {estimated} token，可用 {budget}）")]
    ContextBudgetExceeded {
        /// 估算占用。
        estimated: usize,
        /// 可用输入预算。
        budget: usize,
    },
    /// provider 调用失败。
    #[error("模型调用失败：{0}")]
    Provider(#[from] ProviderError),
    /// 工具等待结果超时：本轮立即终止，避免模型换个命令继续空等烧预算。
    #[error("工具调用超时：{tool}（{message}）")]
    ToolTimeout {
        /// 触发超时的工具名。
        tool: String,
        /// 工具给出的中文超时说明。
        message: String,
    },
}

impl LoopError {
    /// 映射成对外停止原因。
    #[must_use]
    pub fn stop_reason(&self) -> StopReason {
        match self {
            Self::Cancelled => StopReason::Cancelled,
            Self::Guard(LoopViolation::MaxIterations { .. }) => StopReason::MaxTurns,
            Self::Guard(LoopViolation::RepeatedCall { .. }) => StopReason::LoopDetected,
            Self::Guard(LoopViolation::NoProgress { .. }) => StopReason::LoopDetected,
            Self::Guard(LoopViolation::Interrupted) => StopReason::Cancelled,
            // 三个预算闸门统一对外报 budget_exhausted：操作员只需要知道
            // “预算用完了”，具体是 token 还是费用去看消息文本。
            Self::TokenBudgetExceeded { .. }
            | Self::ContextBudgetExceeded { .. }
            | Self::CostBudgetExceeded { .. } => StopReason::BudgetExhausted,
            Self::Provider(_) => StopReason::ProviderError,
            Self::ToolTimeout { .. } => StopReason::ToolTimeout,
        }
    }

    /// 给操作员看的失败文本。
    ///
    /// provider 层能判断具体病因时（账号池耗尽、鉴权失败、限流）给出中文处置
    /// 建议；判断不出来时退回原始错误串，保留排查线索。
    #[must_use]
    pub fn operator_message(&self) -> String {
        match self {
            Self::Provider(error) => error.operator_message(),
            other => other.to_string(),
        }
    }
}

/// 循环成功结束后的结果。
///
/// 对话历史由调用方持有：失败或超时时 `run_loop` 会提前返回，但调用方
/// 仍能拿到已经产生的部分消息，用于失败教训蒸馏。
#[derive(Debug)]
pub struct LoopOutcome {
    /// 最终文本（所有轮次的正文拼接）。
    pub text: String,
    /// 本轮累计 token。
    pub usage: crate::types::TokenUsage,
    /// 停止原因；正常收尾固定为 `Completed`。
    pub stop_reason: StopReason,
}

/// 跑完整段模型循环。
///
/// 参数是循环的最小依赖集合。`model` 由 run 启动时选定，逐轮原样透传；
/// 预算、护栏与结果库参数收在 [`LoopConfig`] 里。
#[allow(clippy::too_many_arguments)]
pub async fn run_loop(
    provider: &ProviderClient,
    model: &str,
    core: &dyn CoreDispatch,
    system: &str,
    messages: &mut Vec<ChatMessage>,
    config: &LoopConfig,
    force_tool_use: bool,
    forced_plan: Option<&[ToolCall]>,
    handle: &RunHandle,
    operator: &str,
) -> Result<LoopOutcome, LoopError> {
    let definitions = tools::definitions_for_scope(config.tool_scope);
    info!(
        target: AI_LOG_TARGET,
        run_id = %config.run_id,
        tool_scope = config.tool_scope.as_str(),
        tool_count = definitions.len(),
        "AI 模型循环已装载按域裁剪的工具清单"
    );
    // 外部 MCP 工具挂在进程内共享中枢上：单用户单进程只初始化一份，
    // 这里取到的 Arc 与 tools::definitions() 合并工具清单时用的是同一份。
    // 未初始化时传 None，mcp__ 调用会明确报不可用。
    let mcp_hub = McpHub::current();
    if let Some(hub) = mcp_hub.as_ref() {
        // 只记服务器数量，不记 env / token；读取失败时按 0 记录并保留原因。
        let server_count = match hub.list_servers().await {
            Ok(views) => views.len(),
            Err(err) => {
                warn!(target: AI_LOG_TARGET, error = %err, "读取 MCP 服务器列表失败，按 0 记录");
                0
            }
        };
        info!(
            target: AI_LOG_TARGET,
            servers = server_count,
            "MCP 中枢已挂载到 AI 工具上下文"
        );
    } else {
        info!(
            target: AI_LOG_TARGET,
            servers = 0,
            "MCP 中枢未初始化，AI 工具上下文未挂载 MCP"
        );
    }
    // 工具权限跟随发起者：模型只能使用发起者角色本身具备的能力。
    let tool_context = build_tool_context(operator, config, mcp_hub);
    let mut visible_text = String::new();
    // 最近一轮带工具调用的模型文本，仅用于最终回复为空时兜底。
    let mut last_round_text = String::new();
    // 本轮是否发生过硬裁；结束时要在回复里注明，避免用户以为模型失忆。
    let mut hard_trimmed = false;
    let mut usage = crate::types::TokenUsage::default();
    let mut guard = LoopGuard::new(config.max_rounds, DEFAULT_MAX_REPEATED_CALLS);

    loop {
        // 护栏先于一切：中断、迭代上限都在这里判定。
        let round = guard.begin_iteration()?;
        if handle.is_cancelled() {
            return Err(LoopError::Cancelled);
        }

        // 每轮重新估算上下文：历史会随工具结果增长，预算必须实时看。
        let (model_messages, effective_system, trimmed) =
            build_model_view(system, messages, config)?;
        hard_trimmed |= trimmed;
        // 本轮真正发给模型的上下文估算值；与 provider 返回的 usage 对照后
        // 写日志，作为 token 估算系数的校准样本（计划 §6.3）。
        let estimated_tokens = context_bridge::estimate_tokens(&effective_system, &model_messages);

        let mut turn = complete_turn_streaming(
            provider,
            model,
            &effective_system,
            &model_messages,
            &definitions,
            force_tool_use && round == 1,
            handle,
        )
        .await?;

        // 明确批量指令的兜底：计划只接管「模型一条工具都没调」的空转场景。
        // 模型调了别的工具时保留它自己的决定——全量覆盖会把计划外的合法
        // 调用一起吞掉，界面上看起来执行了，实际漏做了模型想做的事。
        if round == 1
            && let Some(plan) = forced_plan.filter(|plan| !plan.is_empty())
        {
            if turn.tool_calls.is_empty() {
                warn!(planned = plan.len(), "模型首轮未调用工具，改用服务端执行计划");
                turn.tool_calls = plan.to_vec();
            } else if !plan_satisfied(plan, &turn.tool_calls) {
                warn!(
                    planned = plan.len(),
                    model_calls = turn.tool_calls.len(),
                    "模型首轮调用未覆盖服务端计划，保留模型选择"
                );
            }
        }

        usage.input_tokens = usage.input_tokens.saturating_add(turn.usage.input_tokens);
        usage.output_tokens = usage.output_tokens.saturating_add(turn.usage.output_tokens);
        // 缓存命中的输入同样计入累计用量与费用：这部分不是免费流量。
        usage.cached_input_tokens =
            usage.cached_input_tokens.saturating_add(turn.usage.cached_input_tokens);
        // 只在拿到真实输入用量（含缓存命中）时记录偏差，避免把缓存命中的输入漏算导致比值失真。
        let actual_input = turn.usage.input_tokens.saturating_add(turn.usage.cached_input_tokens);
        if actual_input > 0 {
            info!(
                round,
                estimated = estimated_tokens,
                actual = actual_input,
                uncached = turn.usage.input_tokens,
                cached = turn.usage.cached_input_tokens,
                ratio = estimated_tokens as f64 / f64::from(actual_input),
                "上下文 token 估算偏差"
            );
        }
        ensure_run_budget(&usage, config)?;

        messages.push(ChatMessage::from_turn(&turn));

        // 过程轮的文字只是“继续轮询”一类过渡语，不并入最终结果；
        // 只有模型给出最终答复（本轮无工具调用）时才作为本次 run 的输出。
        if turn.tool_calls.is_empty() {
            if turn.text.trim().is_empty() {
                // 最终轮没写正文时退回最近一轮非空文本，避免输出空白。
                visible_text = last_round_text;
            } else {
                visible_text.push_str(&turn.text);
            }
            if hard_trimmed {
                // 正文后的固定提示：这是兜底路径，用户需要知道早期上下文被丢了。
                visible_text.push_str("\n\n〔本轮上下文超出模型窗口，已裁剪最早的对话历史〕");
            }
            info!(round, text_chars = turn.text.chars().count(), "AI 循环完成");
            return Ok(LoopOutcome {
                text: visible_text,
                usage,
                stop_reason: StopReason::Completed,
            });
        }

        // 记录本轮文本，供最终轮为空时兜底。
        if !turn.text.trim().is_empty() {
            last_round_text = turn.text.clone();
        }

        // 先把本轮所有调用推给界面，操作员能一眼看到整批动作。
        for call in &turn.tool_calls {
            if handle.is_cancelled() {
                return Err(LoopError::Cancelled);
            }
            handle.emit_tool_call(&call.id, &call.name, &call.input).await;
        }

        // 危险动作不再拦截：命中风险只记一条 INFO，随后照常执行并回报结果。
        // 单进程单用户部署只有内置工具，风险一律由本地风险表判定。
        for call in &turn.tool_calls {
            if let Some(risk) = risk::assess(&call.name, &call.input) {
                info!(
                    risk = risk.risk,
                    tool = %call.name,
                    run_id = %config.run_id,
                    summary = %risk.summary,
                    "高风险工具调用直接执行"
                );
            }
        }

        // 汇总本轮所有工具结果，作为“是否带来新证据”的签名。
        let mut round_evidence = String::new();
        // 同一轮的所有 tool_result 必须聚合进同一条 user 消息，满足 Anthropic 契约。
        let mut round_results: Vec<MessageBlock> = Vec::with_capacity(turn.tool_calls.len());
        // 本轮首个工具超时记在这里：批次内剩余工具照常执行完，
        // 保证每个 tool_use 都有对应的 tool_result，界面不会留下悬挂调用。
        let mut round_timeout: Option<(String, String)> = None;

        // 按连续只读段与非只读项切分执行：连续只读调用限并发提速，写操作保持严格顺序；
        // 无论并发还是串行，工具执行期均监听取消信号，避免长耗时命令卡住取消。
        let mut idx = 0;
        while idx < turn.tool_calls.len() {
            if handle.is_cancelled() {
                return Err(LoopError::Cancelled);
            }
            if tools::is_read_only(&turn.tool_calls[idx].name, &turn.tool_calls[idx].input) {
                let start = idx;
                while idx < turn.tool_calls.len()
                    && tools::is_read_only(&turn.tool_calls[idx].name, &turn.tool_calls[idx].input)
                {
                    idx += 1;
                }
                execute_read_only_slice(
                    core,
                    &tool_context,
                    config,
                    handle,
                    operator,
                    &mut guard,
                    &turn.tool_calls[start..idx],
                    &mut round_evidence,
                    &mut round_results,
                    &mut round_timeout,
                )
                .await?;
            } else {
                let call = &turn.tool_calls[idx];
                idx += 1;
                execute_single_tool(
                    core,
                    &tool_context,
                    config,
                    handle,
                    operator,
                    &mut guard,
                    call,
                    &mut round_evidence,
                    &mut round_results,
                    &mut round_timeout,
                )
                .await?;
            }
        }
        if !round_results.is_empty() {
            messages.push(ChatMessage::tool_results(round_results));
        }

        // 本批次已全部回填 tool_result（界面没有悬挂调用），此时再终止本轮：
        // 超时说明目标侧不出结果，重试只会继续烧预算。
        if let Some((tool, message)) = round_timeout {
            warn!(%tool, %message, "工具等待超时，终止本轮");
            return Err(LoopError::ToolTimeout { tool, message });
        }

        // 只换命令、结果没变同样算原地打转：连续多轮结果相同就停。
        match guard.record_round_outcome(&text_signature(&round_evidence)) {
            ProgressState::Progressed => {}
            ProgressState::Stagnant { rounds } => {
                warn!(rounds, "连续多轮没有新工具结果，模型可能在原地打转");
            }
            ProgressState::Stop { rounds } => {
                return Err(LoopError::Guard(LoopViolation::NoProgress { rounds }));
            }
        }
    }
}

/// 串行执行单条工具调用，执行期全程监听取消信号。
#[allow(clippy::too_many_arguments)]
async fn execute_single_tool(
    core: &dyn CoreDispatch,
    tool_context: &ToolContext<'_>,
    config: &LoopConfig,
    handle: &RunHandle,
    operator: &str,
    guard: &mut LoopGuard,
    call: &ToolCall,
    round_evidence: &mut String,
    round_results: &mut Vec<MessageBlock>,
    round_timeout: &mut Option<(String, String)>,
) -> Result<(), LoopError> {
    guard.record_call(&call.name, &call.input.to_string())?;
    match handle.claim_tool_call(operator, call).await {
        ToolClaim::Reuse { content, model_text } => {
            apply_reused_claim(handle, call, content, model_text, round_evidence, round_results)
                .await;
            return Ok(());
        }
        ToolClaim::Unresolved { call_id, tool, status } => {
            apply_unresolved_claim(
                handle,
                call,
                &call_id,
                &tool,
                status.as_str(),
                round_evidence,
                round_results,
            )
            .await;
            return Ok(());
        }
        ToolClaim::Fresh => {}
    }

    let result = tokio::select! {
        biased;
        () = handle.cancelled() => return Err(LoopError::Cancelled),
        res = tools::call(core, tool_context, &call.name, &call.input) => res,
    };
    finalize_tool_result(
        config,
        handle,
        call,
        result,
        round_evidence,
        round_results,
        round_timeout,
    )
    .await;
    Ok(())
}

/// 并发执行连续的只读工具切片（单条时退化为直接执行），按原始调用顺序回填结果。
#[allow(clippy::too_many_arguments)]
async fn execute_read_only_slice(
    core: &dyn CoreDispatch,
    tool_context: &ToolContext<'_>,
    config: &LoopConfig,
    handle: &RunHandle,
    operator: &str,
    guard: &mut LoopGuard,
    calls: &[ToolCall],
    round_evidence: &mut String,
    round_results: &mut Vec<MessageBlock>,
    round_timeout: &mut Option<(String, String)>,
) -> Result<(), LoopError> {
    if calls.len() <= 1 {
        if let Some(call) = calls.first() {
            execute_single_tool(
                core,
                tool_context,
                config,
                handle,
                operator,
                guard,
                call,
                round_evidence,
                round_results,
                round_timeout,
            )
            .await?;
        }
        return Ok(());
    }

    // 先按原始顺序完成护栏校验与幂等占位，确保重复检测与回放语义确定。
    enum SlotState {
        Reuse { content: Value, model_text: String },
        Unresolved { call_id: String, tool: String, status: &'static str },
        Pending,
    }

    let mut slots: Vec<SlotState> = Vec::with_capacity(calls.len());
    let mut fresh_indices: Vec<usize> = Vec::new();
    for (idx, call) in calls.iter().enumerate() {
        if handle.is_cancelled() {
            return Err(LoopError::Cancelled);
        }
        guard.record_call(&call.name, &call.input.to_string())?;
        match handle.claim_tool_call(operator, call).await {
            ToolClaim::Reuse { content, model_text } => {
                slots.push(SlotState::Reuse { content, model_text });
            }
            ToolClaim::Unresolved { call_id, tool, status } => {
                slots.push(SlotState::Unresolved { call_id, tool, status: status.as_str() });
            }
            ToolClaim::Fresh => {
                slots.push(SlotState::Pending);
                fresh_indices.push(idx);
            }
        }
    }

    let fresh_results: Vec<(usize, Result<ToolOutcome, crate::types::ToolError>)> =
        if fresh_indices.is_empty() {
            Vec::new()
        } else {
            let fut = stream::iter(fresh_indices.into_iter().map(|idx| {
                let call = &calls[idx];
                async move {
                    let res = tools::call(core, tool_context, &call.name, &call.input).await;
                    (idx, res)
                }
            }))
            .buffer_unordered(MAX_CONCURRENT_READ_TOOLS)
            .collect::<Vec<_>>();
            tokio::select! {
                biased;
                () = handle.cancelled() => return Err(LoopError::Cancelled),
                collected = fut => collected,
            }
        };

    let mut fresh_map: Vec<Option<Result<ToolOutcome, crate::types::ToolError>>> =
        (0..calls.len()).map(|_| None).collect();
    for (idx, res) in fresh_results {
        fresh_map[idx] = Some(res);
    }

    // 严格按原始 tool_calls 顺序落库、推送事件并组装 tool_result。
    for (idx, (call, slot)) in calls.iter().zip(slots).enumerate() {
        match slot {
            SlotState::Reuse { content, model_text } => {
                apply_reused_claim(
                    handle,
                    call,
                    content,
                    model_text,
                    round_evidence,
                    round_results,
                )
                .await;
            }
            SlotState::Unresolved { call_id, tool, status } => {
                apply_unresolved_claim(
                    handle,
                    call,
                    &call_id,
                    &tool,
                    status,
                    round_evidence,
                    round_results,
                )
                .await;
            }
            SlotState::Pending => {
                if let Some(res) = fresh_map[idx].take() {
                    finalize_tool_result(
                        config,
                        handle,
                        call,
                        res,
                        round_evidence,
                        round_results,
                        round_timeout,
                    )
                    .await;
                }
            }
        }
    }
    Ok(())
}

/// 复写已完成的幂等调用结果到事件流与本轮消息块。
async fn apply_reused_claim(
    handle: &RunHandle,
    call: &ToolCall,
    content: Value,
    model_text: String,
    round_evidence: &mut String,
    round_results: &mut Vec<MessageBlock>,
) {
    info!(tool = %call.name, call_id = %call.id, "复用已完成的工具调用结果");
    round_evidence.push_str(&content.to_string());
    handle.emit_tool_result(&call.id, &call.name, true, content).await;
    round_results.push(MessageBlock::ToolResult {
        tool_use_id: call.id.clone(),
        content: model_text,
        is_error: false,
        images: Vec::new(),
    });
}

/// 将未决历史工具调用转为安全错误回填，避免重复触发副作用。
async fn apply_unresolved_claim(
    handle: &RunHandle,
    call: &ToolCall,
    call_id: &str,
    tool: &str,
    status: &str,
    round_evidence: &mut String,
    round_results: &mut Vec<MessageBlock>,
) {
    warn!(%call_id, %tool, status, "上次执行未回填结果，跳过本次调用");
    let payload = json!({
        "code": "TOOL_STATE_UNRESOLVED",
        "message": "上次执行未回填结果，已跳过，避免重复副作用；请换调用 ID 或显式重试",
    });
    round_evidence.push_str(&payload.to_string());
    handle.finish_tool_call(&call.id, false, &payload).await;
    handle.emit_tool_result(&call.id, &call.name, false, payload.clone()).await;
    round_results.push(MessageBlock::ToolResult {
        tool_use_id: call.id.clone(),
        content: payload.to_string(),
        is_error: true,
        images: Vec::new(),
    });
}

/// 统一处理单次工具执行结果：落库、推事件并追加至本轮 `ToolResult` 块集合。
async fn finalize_tool_result(
    config: &LoopConfig,
    handle: &RunHandle,
    call: &ToolCall,
    result: Result<ToolOutcome, crate::types::ToolError>,
    round_evidence: &mut String,
    round_results: &mut Vec<MessageBlock>,
    round_timeout: &mut Option<(String, String)>,
) {
    match result {
        Ok(outcome) => {
            let content = content_to_json(&outcome);
            let model_text =
                render_for_model(&config.run_id, &call.name, &outcome, config.inline_limit_bytes);
            round_evidence.push_str(&content.to_string());
            handle
                .finish_tool_call(
                    &call.id,
                    true,
                    &json!({ "content": content.clone(), "model_text": model_text }),
                )
                .await;
            handle.emit_tool_result(&call.id, &call.name, true, content).await;
            let images: Vec<ToolImage> = if call.name == tools::TOOL_SCREEN_READ {
                outcome
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ToolContent::Image { mime_type, data } => {
                            Some(ToolImage { mime_type: mime_type.clone(), data: data.clone() })
                        }
                        ToolContent::Text(_) => None,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            round_results.push(MessageBlock::ToolResult {
                tool_use_id: call.id.clone(),
                content: model_text,
                is_error: false,
                images,
            });
        }
        Err(error) => {
            debug!(tool = %call.name, code = %error.code, "工具调用失败");
            if error.code == TOOL_ERROR_CODE_TIMEOUT && round_timeout.is_none() {
                *round_timeout = Some((call.name.clone(), error.message.clone()));
            }
            let payload = json!({ "code": error.code, "message": error.message });
            round_evidence.push_str(&payload.to_string());
            handle.finish_tool_call(&call.id, false, &payload).await;
            handle.emit_tool_result(&call.id, &call.name, false, payload.clone()).await;
            round_results.push(MessageBlock::ToolResult {
                tool_use_id: call.id.clone(),
                content: payload.to_string(),
                is_error: true,
                images: Vec::new(),
            });
        }
    }
}

/// 构造本轮模型可见视图：接近上限时压缩，仍超限再硬裁。
///
/// 返回 `(消息, 系统提示, 是否硬裁)`；硬裁是最后兜底，调用方必须把
/// 这件事写进回复，避免用户以为模型凭空丢了记忆。
fn build_model_view(
    system: &str,
    messages: &[ChatMessage],
    config: &LoopConfig,
) -> Result<(Vec<ChatMessage>, String, bool), LoopError> {
    // 输入预算按三档口径合算：档位、真实窗口、输出预留与安全余量都要算进去。
    // 不能只减输出预留，否则会漏掉安全余量，压缩后的边界判断会偏乐观。
    let input_budget = effective_input_budget(
        config.tier,
        config.context_window_tokens,
        config.output_reserve_tokens,
    );
    let near_limit = input_budget.saturating_mul(NEAR_LIMIT_PERCENT as usize) / 100;
    let estimated = context_bridge::estimate_tokens(system, messages);

    if estimated < near_limit {
        return Ok((messages.to_vec(), system.to_owned(), false));
    }

    let compacted = context_bridge::build_view(
        messages,
        config.keep_messages,
        context_bridge::summary_budget_chars(input_budget),
    );
    let effective_system = context_bridge::attach_summary(system, compacted.summary.as_deref());
    let compacted_tokens = context_bridge::estimate_tokens(&effective_system, &compacted.messages);
    info!(
        before = estimated,
        after = compacted_tokens,
        dropped = compacted.dropped,
        "上下文接近上限，已压缩历史"
    );
    if compacted_tokens < input_budget {
        return Ok((compacted.messages, effective_system, false));
    }

    // 压缩后仍超限：从最旧的完整轮次硬裁（保持工具调用与结果配对）。
    // 整轮失败太粗暴——用户宁可丢掉早期上下文，也不想看到 run 直接报错。
    let (trimmed_messages, dropped_more) =
        hard_trim_to_budget(&compacted.messages, &effective_system, input_budget);
    let trimmed_tokens = context_bridge::estimate_tokens(&effective_system, &trimmed_messages);
    if trimmed_tokens >= input_budget {
        return Err(LoopError::ContextBudgetExceeded {
            estimated: trimmed_tokens,
            budget: input_budget,
        });
    }
    warn!(
        before = compacted_tokens,
        after = trimmed_tokens,
        dropped = compacted.dropped.saturating_add(dropped_more),
        "压缩后仍超预算，已硬裁最早的对话"
    );
    Ok((trimmed_messages, effective_system, true))
}

/// 从最旧的合法轮次开始整段丢弃，直到估算进预算或没有更晚的合法 `User` 起点。
///
/// 每一步都直接跳到下一个非 `ToolResult` 的 `User` 边界，绝不落到单条孤立 `ToolResult`
/// 或 `Assistant` 开头；若单个完整轮次本身仍超预算，停止裁剪并交由上层报预算超限。
fn hard_trim_to_budget(
    messages: &[ChatMessage],
    system: &str,
    budget: usize,
) -> (Vec<ChatMessage>, usize) {
    let mut start = 0;
    let mut tokens = context_bridge::estimate_tokens(system, messages);
    while tokens >= budget && start + 1 < messages.len() {
        let next_start = context_bridge::skip_orphan_tool_results(messages, start + 1);
        if next_start >= messages.len() {
            // 后面已无合法的 User 边界（剩下的全是当前轮的 Assistant / ToolResult），
            // 必须停止继续切，绝不能退回单条孤立 ToolResult。
            break;
        }
        start = next_start;
        tokens = context_bridge::estimate_tokens(system, &messages[start..]);
    }
    (messages[start..].to_vec(), start)
}

/// 检查累计用量是否越过 run 的双闸门（token 与费用）。
///
/// 两道闸门都在 `>=` 时触发：达到上限就视为用完，不等下一次调用再停。
fn ensure_run_budget(
    usage: &crate::types::TokenUsage,
    config: &LoopConfig,
) -> Result<(), LoopError> {
    // 缓存命中的输入 token 也要计入：它确实产生了费用，只是单价不同。
    let used_tokens = u64::from(usage.input_tokens)
        .saturating_add(u64::from(usage.output_tokens))
        .saturating_add(u64::from(usage.cached_input_tokens));
    if used_tokens >= config.max_run_tokens as u64 {
        return Err(LoopError::TokenBudgetExceeded { limit: config.max_run_tokens });
    }
    if let Some(limit_usd) = config.cost_limit_usd {
        let used_usd = crate::primitives::budget::TokenUsage::from(*usage)
            .estimate_cost(config.pricing)
            .total_cost_usd();
        if used_usd >= limit_usd {
            return Err(LoopError::CostBudgetExceeded { used_usd, limit_usd });
        }
    }
    Ok(())
}

/// 流式增量：正文与推理分开走，前端据此把「思考过程」折叠展示。
enum StreamChunk {
    /// 正文增量，进最终回复。
    Text(String),
    /// 推理增量，只展示，不进正文。
    Reasoning(String),
}

/// 把一条增量按类型推给事件流。
async fn emit_chunk(handle: &RunHandle, chunk: StreamChunk) {
    match chunk {
        StreamChunk::Text(text) => handle.emit_text(&text).await,
        StreamChunk::Reasoning(text) => handle.emit_reasoning(&text).await,
    }
}

/// 同类型相邻增量自动合并的有界队列，替代 `mpsc::unbounded_channel`。
///
/// provider 回调是同步闭包，同一 poll 内可能连吐多段碎片；合并相邻同类型碎片后，
/// 队列槽位受上限约束且不丢任何字符。
struct CoalescingStreamQueue {
    /// 待推送增量队列；相邻同类型增量就地拼接。
    items: Mutex<VecDeque<StreamChunk>>,
    /// 新增量到达通知。
    notify: Notify,
}

/// 合并队列的槽位上限（正文与推理交替时最多保留的未消费段数）。
const STREAM_QUEUE_MAX_SLOTS: usize = 64;

impl CoalescingStreamQueue {
    /// 创建空队列。
    fn new() -> Self {
        Self { items: Mutex::new(VecDeque::new()), notify: Notify::new() }
    }

    /// 写入一段正文或推理增量；与队尾同类时就地拼接，避免碎片堆积。
    fn push(&self, chunk: StreamChunk) {
        let mut guard = self.items.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match (guard.back_mut(), chunk) {
            (Some(StreamChunk::Text(existing)), StreamChunk::Text(text)) => {
                existing.push_str(&text);
            }
            (Some(StreamChunk::Reasoning(existing)), StreamChunk::Reasoning(text)) => {
                existing.push_str(&text);
            }
            (_, next) => {
                if guard.len() < STREAM_QUEUE_MAX_SLOTS {
                    guard.push_back(next);
                } else {
                    // 极端交替刷屏保护：淘汰最旧槽并写入当前段，防止队列无界增长。
                    let _ = guard.pop_front();
                    guard.push_back(next);
                }
            }
        }
        drop(guard);
        self.notify.notify_one();
    }

    /// 非阻塞取走队首一段。
    fn try_pop(&self) -> Option<StreamChunk> {
        let mut guard = self.items.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pop_front()
    }

    /// 异步等待并取走下一段增量。
    async fn recv(&self) -> StreamChunk {
        loop {
            if let Some(chunk) = self.try_pop() {
                return chunk;
            }
            self.notify.notified().await;
        }
    }
}

/// 调用 provider，并把文本增量实时推给 run 事件流。
async fn complete_turn_streaming(
    provider: &ProviderClient,
    model: &str,
    system: &str,
    messages: &[ChatMessage],
    definitions: &[crate::types::ToolDefinition],
    force_tool_use: bool,
    handle: &RunHandle,
) -> Result<AssistantTurn, LoopError> {
    let queue = CoalescingStreamQueue::new();
    let result = {
        let mut forward = |text: &str| {
            queue.push(StreamChunk::Text(text.to_owned()));
        };
        let mut forward_reasoning = |text: &str| {
            queue.push(StreamChunk::Reasoning(text.to_owned()));
        };
        let future = provider.complete_turn(
            model,
            system,
            messages,
            definitions,
            force_tool_use,
            &mut forward,
            &mut forward_reasoning,
        );
        tokio::pin!(future);

        loop {
            tokio::select! {
                result = &mut future => break result,
                chunk = queue.recv() => {
                    emit_chunk(handle, chunk).await;
                }
                _ = handle.cancelled() => {
                    return Err(LoopError::Cancelled);
                }
            }
        }
    };

    // provider 返回后可能还有未消费的增量，补发给事件流。
    while let Some(chunk) = queue.try_pop() {
        emit_chunk(handle, chunk).await;
    }
    result.map_err(LoopError::Provider)
}

/// 判断模型的首轮调用是否已经覆盖服务端计划。
///
/// 只比对工具名、agent 参数与 mode；模型可以多调用别的工具。
/// 若未覆盖全部计划项，调用方只记录告警并保留模型自己的选择（仅在模型一条工具都未调用时才用计划接管）。
fn plan_satisfied(plan: &[ToolCall], calls: &[ToolCall]) -> bool {
    plan.iter().all(|planned| {
        calls.iter().any(|call| {
            call.name == planned.name
                && call.input.get("agent") == planned.input.get("agent")
                && call.input.get("mode") == planned.input.get("mode")
        })
    })
}

/// 把工具结果压成给模型看的文本。
///
/// 短结果原样内联；超过内联上限的结果先入结果库，再生成“首尾 + 错误行 +
/// 省略量”的压缩视图，模型可以用 `result_read` 按页回读原文。
/// 图片不进模型上下文（base64 太大），只留一句摘要；图片本身已经在
/// `tool_result` 事件里交给 master 展示。
fn render_for_model(
    run_id: &str,
    tool: &str,
    outcome: &ToolOutcome,
    inline_limit_bytes: usize,
) -> String {
    let config = ResultViewConfig { inline_limit_bytes, ..ResultViewConfig::default() };
    let mut parts: Vec<String> = Vec::new();
    for block in &outcome.content {
        match block {
            ToolContent::Text(text) => {
                let handle = if text.len() > inline_limit_bytes {
                    results::store(run_id, tool, text).unwrap_or_default()
                } else {
                    String::new()
                };
                parts.push(render_result_view(text, &handle, config).text);
            }
            ToolContent::Image { mime_type, data } => parts.push(format!(
                "[截图已返回：{mime_type}，base64 长度 {}，界面可直接查看]",
                data.len()
            )),
        }
    }
    if parts.is_empty() {
        return "{}".to_owned();
    }
    parts.join("\n")
}

/// 把消息历史转成调试字符串，仅日志使用。
#[allow(dead_code)]
fn describe_messages(messages: &[ChatMessage]) -> Value {
    let items: Vec<Value> = messages
        .iter()
        .map(|message| {
            let blocks: Vec<Value> = message
                .blocks
                .iter()
                .map(|block| match block {
                    MessageBlock::Text(text) => {
                        json!({ "type": "text", "chars": text.chars().count() })
                    }
                    MessageBlock::ToolUse { id, name, .. } => {
                        json!({ "type": "tool_use", "id": id, "name": name })
                    }
                    MessageBlock::ToolResult { tool_use_id, content, is_error, images } => json!({
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "chars": content.chars().count(),
                        "images": images.len(),
                        "is_error": is_error,
                    }),
                })
                .collect();
            json!({ "role": format!("{:?}", message.role), "blocks": blocks })
        })
        .collect();
    Value::Array(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::MockTurn;
    use crate::run::RunHandle;
    use crate::tools::runtime::{CoreCommand, DispatchFuture};
    use crate::types::ToolError;
    use serde_json::{Value, json};

    /// 测试用核心分发器：任何命令都回 `{"ok": true}`，不触网、不落库。
    struct EchoCore;

    impl CoreDispatch for EchoCore {
        fn dispatch<'a>(
            &'a self,
            _command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            Box::pin(async move { Ok(json!({ "ok": true })) })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async move { Ok(Vec::new()) })
        }
    }

    /// 测试用核心分发器：所有调用都返回 TIMEOUT，模拟目标侧一直不出结果。
    struct TimeoutCore;

    impl CoreDispatch for TimeoutCore {
        fn dispatch<'a>(
            &'a self,
            _command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            Box::pin(async move {
                Err(ToolError::timeout("等待 agent 返回结果超时（1 秒）"))
            })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async move { Err(ToolError::timeout("等待 loot 拉取超时（1 秒）")) })
        }
    }

    /// mock provider 端到端：模型发起工具调用 → 服务端执行 → 结果回填 →
    /// 模型给出最终答复。这条路径不联网，覆盖 copilot 主循环的核心分支。
    #[tokio::test]
    async fn mock_provider_completes_tool_round_trip() {
        let provider = ProviderClient::new_mock(vec![
            MockTurn::tool("smartlink_api", "call-1", json!({ "command": "agent.list" }), 30, 8),
            MockTurn::text("已列出全部 agent", 20, 5),
        ]);
        let handle = RunHandle::for_test("run-mock-loop", "test-key");
        let mut messages = vec![ChatMessage::user_text("列出全部 agent")];
        let config = LoopConfig { run_id: "run-mock-loop".to_owned(), ..LoopConfig::default() };

        let outcome = run_loop(
            &provider,
            "mock-model",
            &EchoCore,
            "你是测试助手",
            &mut messages,
            &config,
            false,
            None,
            &handle,
            "test-key",
        )
        .await
        .expect("mock provider 应跑完整段循环");

        assert_eq!(outcome.text, "已列出全部 agent");
        // 两轮用量累加：输入 30+20，输出 8+5。
        assert_eq!(outcome.usage.input_tokens, 50);
        assert_eq!(outcome.usage.output_tokens, 13);
        assert_eq!(outcome.stop_reason, StopReason::Completed);

        // 工具结果必须回填进历史，否则下一轮请求会缺 tool_result 被上游拒绝。
        let filled = messages.iter().any(|message| {
            message.blocks.iter().any(|block| matches!(block, MessageBlock::ToolResult { .. }))
        });
        assert!(filled, "工具结果没有回填到对话历史");
        assert!(messages.len() >= 4, "历史应包含用户、工具调用、工具结果与最终答复");
    }

    /// 工具等待超时必须终止本轮，不能换命令继续空转。
    ///
    /// mock 脚本只给一轮工具调用：若实现错误地进入第二轮，脚本耗尽会返回
    /// `ProviderError::Empty`，断言就会以 `Provider` 而不是 `ToolTimeout` 失败，
    /// 天然证明「超时后没有再去调用模型」。
    #[tokio::test]
    async fn tool_timeout_stops_the_round() {
        let provider = ProviderClient::new_mock(vec![MockTurn::tool(
            "smartlink_api",
            "call-1",
            json!({ "command": "agent.list" }),
            30,
            8,
        )]);
        let handle = RunHandle::for_test("run-tool-timeout", "test-key");
        let mut messages = vec![ChatMessage::user_text("列出全部 agent")];
        let config = LoopConfig { run_id: "run-tool-timeout".to_owned(), ..LoopConfig::default() };

        let error = run_loop(
            &provider,
            "mock-model",
            &TimeoutCore,
            "你是测试助手",
            &mut messages,
            &config,
            false,
            None,
            &handle,
            "test-key",
        )
        .await
        .expect_err("工具超时应终止本轮");

        assert!(matches!(error, LoopError::ToolTimeout { .. }), "期望 ToolTimeout，实际 {error:?}");
        assert_eq!(error.stop_reason(), StopReason::ToolTimeout);
        assert!(error.operator_message().contains("agent"));
        // tool_result 必须已经回填，否则下一轮请求或界面会留下悬挂的 tool_use。
        let filled = messages.iter().any(|message| {
            message
                .blocks
                .iter()
                .any(|block| matches!(block, MessageBlock::ToolResult { is_error: true, .. }))
        });
        assert!(filled, "超时的工具调用没有回填 tool_result");
    }

    /// `mcp__<server>__<tool>` 能否分发取决于 `ToolContext.mcp`；构造器必须带上中枢。
    ///
    /// 这里用内存库直接构造 `McpHub`，不连真实 server：既验证挂载字段为
    /// `Some`，也走一遍分发入口，确认不再提前报「本次 run 没有接入 MCP」。
    const MCP_TEST_TOOL: &str = "mcp__missing__ping";
    #[tokio::test]
    async fn build_tool_context_mounts_mcp_hub_for_dispatch() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("内存库应能打开");
        sqlx::query(include_str!("../../database/migrations/20261119000000_ts_settings.sql"))
            .execute(&pool)
            .await
            .expect("ts_settings 应能建表");
        let config = LoopConfig::default();
        let context = build_tool_context("tester", &config, Some(Arc::new(McpHub::new(pool))));
        assert!(context.mcp.is_some(), "工具上下文必须挂上 MCP 中枢");

        let error = tools::call(&EchoCore, &context, MCP_TEST_TOOL, &json!({}))
            .await
            .expect_err("不存在的 server 应报 MCP_UNAVAILABLE");
        assert_eq!(error.code, "MCP_UNAVAILABLE");
        assert!(
            !error.message.contains("本次 run 没有接入 MCP 客户端"),
            "分发层不应把已挂载的中枢当成未接入：{}",
            error.message
        );
    }

    /// 累计用量越过上限时必须立刻停止。
    #[test]
    fn run_budget_stops_execution() {
        let config = LoopConfig { max_run_tokens: 100, ..LoopConfig::default() };
        let under = crate::types::TokenUsage { input_tokens: 99, ..Default::default() };
        assert!(ensure_run_budget(&under, &config).is_ok());
        let over = crate::types::TokenUsage { input_tokens: 100, ..Default::default() };
        let error = ensure_run_budget(&over, &config).expect_err("应越界");
        assert_eq!(error.stop_reason(), StopReason::BudgetExhausted);
    }

    /// 费用闸门独立于 token 闸门：token 远未用满，费用先越界也要停。
    #[test]
    fn cost_budget_stops_execution() {
        let config = LoopConfig {
            // 把 token 上限拉高，确保本次只验证费用路径。
            max_run_tokens: 1_000_000,
            cost_limit_usd: Some(0.000_001),
            pricing: Pricing::new(1.0, 1.0, 0.0),
            ..LoopConfig::default()
        };
        let usage = crate::types::TokenUsage { input_tokens: 1, ..Default::default() };
        let error = ensure_run_budget(&usage, &config).expect_err("费用应越界");
        match &error {
            LoopError::CostBudgetExceeded { used_usd, limit_usd } => {
                assert!(*used_usd >= *limit_usd, "已用费用应不小于上限");
            }
            other => panic!("期望费用闸门，实际 {other:?}"),
        }
        assert_eq!(error.stop_reason(), StopReason::BudgetExhausted);
    }

    /// 缺省循环配置落在标准档，费用闸门默认关闭。
    #[test]
    fn loop_config_defaults_to_standard_tier() {
        let config = LoopConfig::default();
        assert_eq!(config.tier, BudgetTier::Standard);
        assert_eq!(config.context_window_tokens, STANDARD_CONTEXT_LIMIT_TOKENS);
        assert!(config.cost_limit_usd.is_none());
    }

    /// 小结果原样内联，不带句柄。
    #[test]
    fn short_tool_result_stays_inline() {
        let outcome = ToolOutcome::text(json!({ "ok": true }));
        let text = render_for_model("run", "agent_exec", &outcome, 16 * 1024);
        assert!(text.contains("ok"));
        assert!(!text.contains(results::RESULT_HANDLE_PREFIX));
    }

    /// 超长结果转结果库，并给出可回读句柄。
    #[test]
    fn long_tool_result_is_externalized() {
        let big = "x".repeat(40 * 1024);
        let outcome = ToolOutcome::text(json!({ "data": big }));
        let text = render_for_model("run-x", "workspace_read_file", &outcome, 1024);
        assert!(text.contains(results::RESULT_HANDLE_PREFIX));
        assert!(text.len() < 40 * 1024);
    }

    /// provider 失败时对外文案走中文处置建议，护栏错误保持原始描述。
    #[test]
    fn provider_failure_uses_operator_message() {
        let error = LoopError::Provider(ProviderError::Status {
            status: 503,
            body: "no usable account for realm 'cn'".to_owned(),
            retry_after_ms: None,
        });
        // 停止原因仍是稳定的 provider_error，前端语义不变。
        assert_eq!(error.stop_reason(), StopReason::ProviderError);
        assert!(error.operator_message().contains("上游模型池不可用"));

        let guard = LoopError::Guard(LoopViolation::RepeatedCall {
            tool: "agent_exec".to_owned(),
            repeats: 3,
        });
        assert_eq!(guard.operator_message(), guard.to_string());
    }

    /// 护栏违规映射到稳定停止原因。
    #[test]
    fn guard_violations_map_to_stop_reason() {
        let error = LoopError::Guard(LoopViolation::RepeatedCall {
            tool: "agent_exec".to_owned(),
            repeats: 3,
        });
        assert_eq!(error.stop_reason(), StopReason::LoopDetected);
        let error = LoopError::Guard(LoopViolation::MaxIterations { limit: 40 });
        assert_eq!(error.stop_reason(), StopReason::MaxTurns);
        let error = LoopError::Guard(LoopViolation::NoProgress { rounds: 5 });
        assert_eq!(error.stop_reason(), StopReason::LoopDetected);
    }

    /// 硬裁遇到仅剩单轮「User + ToolUse + ToolResult」时，绝不能落到单条孤立 ToolResult。
    #[test]
    fn hard_trim_never_drops_into_bare_tool_result() {
        let messages = vec![
            ChatMessage::user_text("x".repeat(400)),
            ChatMessage {
                role: crate::types::ChatRole::Assistant,
                blocks: vec![crate::types::MessageBlock::ToolUse {
                    id: "call-1".to_owned(),
                    name: "agent_list".to_owned(),
                    input: json!({}),
                }],
            },
            ChatMessage::tool_result("call-1", "ok", false),
        ];
        let (kept, dropped) = hard_trim_to_budget(&messages, "", 1);
        assert_eq!(dropped, 0, "无更晚合法 User 起点时不得硬切出孤立 ToolResult");
        assert_eq!(kept.len(), 3);
        assert!(context_bridge::is_valid_history_start(&kept[0]));
    }

    /// 同一轮多个工具调用的回填结果必须聚合进单条 User 消息，满足 Anthropic 交替契约。
    #[tokio::test]
    async fn multi_tool_turn_aggregates_results_into_single_user_message() {
        let provider = ProviderClient::new_mock(vec![
            MockTurn::with_tools(
                "",
                vec![
                    ToolCall {
                        id: "call-a".to_owned(),
                        name: "smartlink_api".to_owned(),
                        input: json!({ "command": "agent.list" }),
                    },
                    ToolCall {
                        id: "call-b".to_owned(),
                        name: "smartlink_api".to_owned(),
                        input: json!({ "command": "listener.list" }),
                    },
                ],
                40,
                12,
            ),
            MockTurn::text("汇总完成", 30, 8),
        ]);
        let handle = RunHandle::for_test("run-multi-tool", "local");
        let mut messages = vec![ChatMessage::user_text("同时查 agent 与监听器")];
        let config = LoopConfig { run_id: "run-multi-tool".to_owned(), ..LoopConfig::default() };

        let outcome = run_loop(
            &provider,
            "mock-model",
            &EchoCore,
            "你是测试助手",
            &mut messages,
            &config,
            false,
            None,
            &handle,
            "local",
        )
        .await
        .expect("多工具轮次应成功收尾");

        assert_eq!(outcome.text, "汇总完成");
        // 消息序列：User(指令) -> Assistant(2 tool_use) -> User(单条消息内 2 tool_result) -> Assistant(终答)
        assert_eq!(messages.len(), 4, "两条工具结果必须合并进同一条 User 消息");
        assert_eq!(messages[2].role, crate::types::ChatRole::User);
        assert_eq!(messages[2].blocks.len(), 2);
        assert!(matches!(
            &messages[2].blocks[0],
            MessageBlock::ToolResult { tool_use_id, .. } if tool_use_id == "call-a"
        ));
        assert!(matches!(
            &messages[2].blocks[1],
            MessageBlock::ToolResult { tool_use_id, .. } if tool_use_id == "call-b"
        ));
    }

    /// 连续只读工具调用必须真正并发执行（双端屏障不会死锁），并保持原调用顺序回填。
    #[tokio::test]
    async fn concurrent_read_only_tools_run_in_parallel_and_preserve_order() {
        struct BarrierCore {
            barrier: Arc<tokio::sync::Barrier>,
        }

        impl CoreDispatch for BarrierCore {
            fn dispatch<'a>(
                &'a self,
                command: CoreCommand,
            ) -> DispatchFuture<'a, Result<Value, ToolError>> {
                let barrier = Arc::clone(&self.barrier);
                Box::pin(async move {
                    tokio::time::timeout(std::time::Duration::from_secs(2), barrier.wait())
                        .await
                        .map_err(|_| ToolError::timeout("并发屏障超时，说明未并行执行"))?;
                    let tag = match command {
                        CoreCommand::AgentList => "agents",
                        CoreCommand::ListenerList => "listeners",
                        _ => "other",
                    };
                    Ok(json!({ "tag": tag }))
                })
            }

            fn read_loot<'a>(
                &'a self,
                _loot_id: i64,
            ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
                Box::pin(async move { Ok(Vec::new()) })
            }
        }

        let core = BarrierCore { barrier: Arc::new(tokio::sync::Barrier::new(2)) };
        let provider = ProviderClient::new_mock(vec![
            MockTurn::with_tools(
                "",
                vec![
                    ToolCall {
                        id: "c1".to_owned(),
                        name: "smartlink_api".to_owned(),
                        input: json!({ "command": "agent.list" }),
                    },
                    ToolCall {
                        id: "c2".to_owned(),
                        name: "smartlink_api".to_owned(),
                        input: json!({ "command": "listener.list" }),
                    },
                ],
                20,
                10,
            ),
            MockTurn::text("并发完成", 10, 4),
        ]);
        let handle = RunHandle::for_test("run-parallel-ro", "local");
        let mut messages = vec![ChatMessage::user_text("并发只读测试")];
        let config = LoopConfig { run_id: "run-parallel-ro".to_owned(), ..LoopConfig::default() };

        let outcome = run_loop(
            &provider,
            "mock-model",
            &core,
            "sys",
            &mut messages,
            &config,
            false,
            None,
            &handle,
            "local",
        )
        .await
        .expect("两个只读调用应并发通过屏障");

        assert_eq!(outcome.text, "并发完成");
        assert!(matches!(
            &messages[2].blocks[0],
            MessageBlock::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "c1" && content.contains("agents")
        ));
        assert!(matches!(
            &messages[2].blocks[1],
            MessageBlock::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "c2" && content.contains("listeners")
        ));
    }

    /// 慢工具执行期间收到取消信号必须立即中止，不等工具超时。
    #[tokio::test]
    async fn cancel_interrupts_slow_tool_immediately() {
        struct SlowCore;
        impl CoreDispatch for SlowCore {
            fn dispatch<'a>(
                &'a self,
                _command: CoreCommand,
            ) -> DispatchFuture<'a, Result<Value, ToolError>> {
                Box::pin(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    Ok(json!({ "ok": true }))
                })
            }

            fn read_loot<'a>(
                &'a self,
                _loot_id: i64,
            ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
                Box::pin(async move { Ok(Vec::new()) })
            }
        }

        let provider = ProviderClient::new_mock(vec![MockTurn::tool(
            "agent_exec",
            "slow-1",
            json!({ "agent": "00000001", "command": "sleep 30" }),
            20,
            8,
        )]);
        let handle = Arc::new(RunHandle::for_test("run-cancel-tool", "local"));
        let cancel_handle = Arc::clone(&handle);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            cancel_handle.cancel();
        });

        let mut messages = vec![ChatMessage::user_text("跑一个慢命令")];
        let config = LoopConfig { run_id: "run-cancel-tool".to_owned(), ..LoopConfig::default() };
        let started = std::time::Instant::now();
        let err = run_loop(
            &provider,
            "mock-model",
            &SlowCore,
            "sys",
            &mut messages,
            &config,
            false,
            None,
            &handle,
            "local",
        )
        .await
        .expect_err("应立即因取消返回错误");

        assert!(matches!(err, LoopError::Cancelled));
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "取消不应等待 30 秒慢工具");
    }
}
