//! 模型循环：一轮轮调用 provider，执行工具，把结果回填给模型。
//!
//! 借鉴 claw-code 的 tool_use / tool_result 配对规则：模型返回的每个
//! `tool_use` 都必须在同一条用户消息里回填一个 `tool_result`，即使工具
//! 执行失败也要回填错误文本，否则下一轮请求会被上游拒绝。

use red_cell_common::config::OperatorRole;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::ai::confirm::{self, CONFIRM_TOKEN_TTL_SECS};
use crate::ai::provider::{ProviderClient, ProviderError};
use crate::ai::run::RunHandle;
use crate::ai::session::SessionApi;
use crate::ai::tools::{self, ToolContext};
use crate::ai::types::{
    AssistantTurn, ChatMessage, MessageBlock, ToolCall, ToolContent, ToolOutcome, content_to_json,
};

/// 回填给模型的单条工具结果最大字符数。
///
/// 64 KiB 足够放命令输出与报错，又不会因为一次 `cat` 大文件把上下文撑爆。
const MAX_TOOL_TEXT_CHARS: usize = 64 * 1024;

/// 循环终止原因。
#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    /// 用户取消。
    #[error("任务已取消")]
    Cancelled,
    /// 危险动作未获确认或确认超时。
    #[error("危险动作未确认：{0}")]
    ConfirmDenied(String),
    /// 达到最大模型轮次。
    #[error("达到最大工具轮次 {0}")]
    RoundLimit(u32),
    /// provider 调用失败。
    #[error("模型调用失败：{0}")]
    Provider(#[from] ProviderError),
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
    pub usage: crate::ai::types::TokenUsage,
}

/// 跑完整段模型循环。
///
/// 参数是循环的最小依赖集合；拆成结构体会让只读借用关系变复杂，
/// 因此在调用点保持显式传参。`model` 由 run 启动时选定，逐轮原样透传。
#[allow(clippy::too_many_arguments)]
pub async fn run_loop(
    provider: &ProviderClient,
    model: &str,
    session: &SessionApi,
    system: &str,
    messages: &mut Vec<ChatMessage>,
    max_rounds: u32,
    force_tool_use: bool,
    forced_plan: Option<&[ToolCall]>,
    handle: &RunHandle,
    confirm_secret: &[u8; 32],
    operator: &str,
    role: OperatorRole,
    run_id: &str,
) -> Result<LoopOutcome, LoopError> {
    let definitions = tools::definitions();
    // 工具权限跟随发起者：模型只能使用发起者角色本身具备的能力。
    let tool_context = ToolContext { operator, role };
    let mut visible_text = String::new();
    // 最近一轮带工具调用的模型文本，仅用于最终回复为空时兜底。
    let mut last_round_text = String::new();
    let mut usage = crate::ai::types::TokenUsage::default();

    for round in 0..max_rounds {
        if handle.is_cancelled() {
            return Err(LoopError::Cancelled);
        }

        let mut turn = complete_turn_streaming(
            provider,
            model,
            system,
            messages,
            &definitions,
            force_tool_use && round == 0,
            handle,
        )
        .await?;

        // 明确批量指令的兜底：模型首轮没有调用工具，或漏掉了计划中的 agent 时，
        // 改用服务端根据实时列表算出的执行计划。否则会出现“回复一段介绍、
        // 界面显示已完成、实际一条记录都没删”的空转。
        if round == 0
            && let Some(plan) = forced_plan.filter(|plan| !plan.is_empty())
            && !plan_satisfied(plan, &turn.tool_calls)
        {
            warn!(
                planned = plan.len(),
                model_calls = turn.tool_calls.len(),
                "模型未按计划调用工具，改用服务端执行计划"
            );
            turn.tool_calls = plan.to_vec();
        }

        usage.input_tokens = usage.input_tokens.saturating_add(turn.usage.input_tokens);
        usage.output_tokens = usage.output_tokens.saturating_add(turn.usage.output_tokens);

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
            info!(round, text_chars = turn.text.chars().count(), "AI 循环完成");
            return Ok(LoopOutcome { text: visible_text, usage });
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

        // 收集本批次危险动作；当前 run 内已批准过的同类动作直接放行。
        let mut risky: Vec<(String, Value, String)> = Vec::new();
        for call in &turn.tool_calls {
            let Some(risk) = confirm::assess(&call.name, &call.input) else {
                continue;
            };
            if handle.is_auto_approved(&call.name, &call.input).await {
                continue;
            }
            risky.push((call.name.clone(), call.input.clone(), risk.summary));
        }

        // 同一次模型回复里的危险动作合并成一个批次，只弹一次确认。
        if !risky.is_empty() {
            let exp_secs = confirm::now_secs().saturating_add(CONFIRM_TOKEN_TTL_SECS);
            let scope: Vec<(String, Value)> =
                risky.iter().map(|(tool, args, _)| (tool.clone(), args.clone())).collect();
            let token =
                confirm::issue_batch_token(confirm_secret, run_id, &scope, operator, exp_secs)
                    .map_err(LoopError::ConfirmDenied)?;
            let count = risky.len();
            let approved = handle
                .wait_confirmation(token, risky, confirm::RISK_CRITICAL.to_owned(), exp_secs)
                .await;
            if !approved {
                warn!(count, "危险动作未确认，终止 run");
                return Err(LoopError::ConfirmDenied(format!("{count} 项危险动作")));
            }
        }

        for call in &turn.tool_calls {
            if handle.is_cancelled() {
                return Err(LoopError::Cancelled);
            }
            match tools::call(session, &tool_context, &call.name, &call.input).await {
                Ok(outcome) => {
                    let content = content_to_json(&outcome);
                    let model_text = render_for_model(&outcome);
                    handle.emit_tool_result(&call.id, &call.name, true, content).await;
                    messages.push(ChatMessage::tool_result(&call.id, model_text, false));
                }
                Err(error) => {
                    debug!(tool = %call.name, code = %error.code, "工具调用失败");
                    let payload = json!({ "code": error.code, "message": error.message });
                    handle.emit_tool_result(&call.id, &call.name, false, payload.clone()).await;
                    messages.push(ChatMessage::tool_result(&call.id, payload.to_string(), true));
                }
            }
        }
    }

    Err(LoopError::RoundLimit(max_rounds))
}

/// 调用 provider，并把文本增量实时推给 run 事件流。
async fn complete_turn_streaming(
    provider: &ProviderClient,
    model: &str,
    system: &str,
    messages: &[ChatMessage],
    definitions: &[crate::ai::types::ToolDefinition],
    force_tool_use: bool,
    handle: &RunHandle,
) -> Result<AssistantTurn, LoopError> {
    let (sender, mut receiver) = mpsc::unbounded_channel::<String>();
    let result = {
        let mut forward = |text: &str| {
            // 接收端只用于实时转发；发送失败说明 run 已被丢弃，忽略即可。
            let _ = sender.send(text.to_owned());
        };
        let future = provider.complete_turn(
            model,
            system,
            messages,
            definitions,
            force_tool_use,
            &mut forward,
        );
        tokio::pin!(future);

        loop {
            tokio::select! {
                result = &mut future => break result,
                Some(chunk) = receiver.recv() => {
                    handle.emit_text(&chunk).await;
                }
                _ = handle.cancelled() => {
                    return Err(LoopError::Cancelled);
                }
            }
        }
    };

    // provider 返回后可能还有未消费的增量，补发给事件流。
    while let Ok(chunk) = receiver.try_recv() {
        handle.emit_text(&chunk).await;
    }
    result.map_err(LoopError::Provider)
}

/// 判断模型的首轮调用是否已经覆盖服务端计划。
///
/// 只比对工具名、agent 参数与 mode；模型可以多调用别的工具，但计划里的
/// 每个注销目标都必须出现，否则视为漏项并整体替换成计划。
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
/// 图片不进模型上下文（base64 太大），只留一句摘要；图片本身已经在
/// `tool_result` 事件里交给 master 展示。
fn render_for_model(outcome: &ToolOutcome) -> String {
    let mut parts: Vec<String> = Vec::new();
    for block in &outcome.content {
        match block {
            ToolContent::Text(text) => parts.push(truncate_chars(text, MAX_TOOL_TEXT_CHARS)),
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

/// 按字符数截断。
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut output: String = text.chars().take(max_chars).collect();
    output.push_str("\n…(已截断)");
    output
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
                    MessageBlock::ToolResult { tool_use_id, content, is_error } => json!({
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "chars": content.chars().count(),
                        "is_error": is_error,
                    }),
                })
                .collect();
            json!({ "role": format!("{:?}", message.role), "blocks": blocks })
        })
        .collect();
    Value::Array(items)
}
