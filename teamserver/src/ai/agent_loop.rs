//! 模型循环：一轮轮调用 provider，执行工具，把结果回填给模型。
//!
//! 借鉴 claw-code 的 tool_use / tool_result 配对规则：模型返回的每个
//! `tool_use` 都必须在同一条用户消息里回填一个 `tool_result`，即使工具
//! 执行失败也要回填错误文本，否则下一轮请求会被上游拒绝。

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::ai::confirm::{self, CONFIRM_TOKEN_TTL_SECS};
use crate::ai::provider::{ProviderClient, ProviderError};
use crate::ai::run::RunHandle;
use crate::ai::session::SessionApi;
use crate::ai::tools;
use crate::ai::types::{
    AssistantTurn, ChatMessage, MessageBlock, ToolContent, ToolOutcome, content_to_json,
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
#[derive(Debug)]
pub struct LoopOutcome {
    /// 最终文本（所有轮次的正文拼接）。
    pub text: String,
    /// 完整对话历史，供会话续跑复用。
    pub messages: Vec<ChatMessage>,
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
    mut messages: Vec<ChatMessage>,
    max_rounds: u32,
    handle: &RunHandle,
    confirm_secret: &[u8; 32],
    operator: &str,
    run_id: &str,
) -> Result<LoopOutcome, LoopError> {
    let definitions = tools::definitions();
    let mut visible_text = String::new();
    let mut usage = crate::ai::types::TokenUsage::default();

    for round in 0..max_rounds {
        if handle.is_cancelled() {
            return Err(LoopError::Cancelled);
        }

        let turn =
            complete_turn_streaming(provider, model, system, &messages, &definitions, handle)
                .await?;

        usage.input_tokens = usage.input_tokens.saturating_add(turn.usage.input_tokens);
        usage.output_tokens = usage.output_tokens.saturating_add(turn.usage.output_tokens);
        visible_text.push_str(&turn.text);

        messages.push(ChatMessage::from_turn(&turn));

        if turn.tool_calls.is_empty() {
            info!(round, text_chars = turn.text.chars().count(), "AI 循环完成");
            return Ok(LoopOutcome { text: visible_text, messages, usage });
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
            match tools::call(session, &call.name, &call.input).await {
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
    handle: &RunHandle,
) -> Result<AssistantTurn, LoopError> {
    let (sender, mut receiver) = mpsc::unbounded_channel::<String>();
    let result = {
        let mut forward = |text: &str| {
            // 接收端只用于实时转发；发送失败说明 run 已被丢弃，忽略即可。
            let _ = sender.send(text.to_owned());
        };
        let future = provider.complete_turn(model, system, messages, definitions, &mut forward);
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
