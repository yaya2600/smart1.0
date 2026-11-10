//! MCP 对外暴露的工具与资源。
//!
//! 工具面刻意压到 3 个：
//! - `agent_exec`：执行命令/脚本/抓屏；
//! - `file_transfer`：双向传文件；
//! - `run_task`：把自然语言任务交给 teamserver 内置 AI。
//!
//! 查询类操作不占工具名额：`agents://list` 资源直接给出 agent 列表，
//! `ai://runs/{runId}` 资源给出 AI 进度。

use std::net::SocketAddr;
use std::time::Duration;

use red_cell_common::config::McpServerConfig;
use serde_json::{Value, json};
use tracing::warn;

use ai_core::budget::BudgetTier;

use crate::ai::run::{AiRuntime, RunSnapshot, RunStatus, StartRequestOptions};
use crate::ai::session::SessionApi;
use crate::ai::tools::{self, MCP_TOOL_PREFIX, TOOL_AGENT_EXEC, TOOL_FILE_TRANSFER, ToolContext};
use crate::ai::types::{ToolDefinition, ToolError, content_to_json};
use crate::api::ApiIdentity;
use crate::api::api_routes;
use crate::api::session::SessionCredential;
use crate::app::TeamserverState;

use super::protocol::RpcFailure;

/// MCP 工具名：把自然语言任务交给内置 AI。
pub const TOOL_RUN_TASK: &str = "run_task";

/// `run_task` 的 action：启动一次 AI run。
const ACTION_START: &str = "start";
/// `run_task` 的 action：读取进度。
const ACTION_STATUS: &str = "status";
/// `run_task` 的 action：取消。
const ACTION_CANCEL: &str = "cancel";
/// `run_task` 的 action：确认待确认动作。
const ACTION_CONFIRM: &str = "confirm";

/// `wait=true` 时默认等待 120 秒：够一次多轮工具调用，又不至于让客户端超时。
const DEFAULT_WAIT_SECS: u64 = 120;
/// 单次等待上限 600 秒，和内部工具的执行上限保持一致。
const MAX_WAIT_SECS: u64 = 600;
/// 轮询间隔 400ms：run 状态变化不频繁，再快只是空转。
const RUN_POLL_INTERVAL: Duration = Duration::from_millis(400);

/// agent 列表资源的 URI。
const RESOURCE_AGENTS: &str = "agents://list";
/// AI run 资源的 URI 前缀。
const RESOURCE_AI_RUN_PREFIX: &str = "ai://runs/";

/// 返回 `tools/list` 的工具数组。
///
/// 内置面仍只暴露 `agent_exec` / `file_transfer` / `run_task` 三个；
/// 外部 MCP 工具以 `mcp.<server>.<tool>` 命名整体追加，调用侧统一走
/// 内置工具层，因此同样受发起者角色与确认机制约束。
pub async fn tool_definitions(mcp_servers: &[McpServerConfig]) -> Vec<Value> {
    let mut tools: Vec<Value> = tools::with_external(mcp_servers)
        .await
        .into_iter()
        .filter(|definition| {
            definition.name == TOOL_AGENT_EXEC
                || definition.name == TOOL_FILE_TRANSFER
                || definition.name.starts_with(MCP_TOOL_PREFIX)
        })
        .map(|definition| definition_to_json(&definition))
        .collect();
    tools.push(run_task_definition());
    tools
}

/// 把内部工具定义转换成 MCP 的 `inputSchema` 结构。
fn definition_to_json(definition: &ToolDefinition) -> Value {
    json!({
        "name": definition.name,
        "description": definition.description.clone(),
        "inputSchema": definition.input_schema,
    })
}

/// `run_task` 的工具定义。
fn run_task_definition() -> Value {
    json!({
        "name": TOOL_RUN_TASK,
        "description": "把自然语言任务交给 teamserver 内置 AI 执行。start 启动并返回 run_id；status 读取进度与事件；confirm 用 pending.token 放行危险动作；cancel 终止。start 默认等待到结束或待确认。",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [ACTION_START, ACTION_STATUS, ACTION_CANCEL, ACTION_CONFIRM],
                    "description": "要执行的动作"
                },
                "instruction": {
                    "type": "string",
                    "description": "action=start 时的自然语言指令，例如“列出所有 agent 并给我 Windows 的”"
                },
                "session_id": {
                    "type": "string",
                    "description": "可选会话 ID；同一会话复用最近 40 条对话"
                },
                "provider": {
                    "type": "string",
                    "description": "可选供应商 ID；省略时用 profile 的默认供应商"
                },
                "model": {
                    "type": "string",
                    "description": "可选模型名；必须属于所选供应商，省略时用其默认模型"
                },
                "tier": {
                    "type": "string",
                    "enum": ["standard", "extended", "deep"],
                    "description": "可选预算档位；省略时用 profile 的 ContextTier"
                },
                "deep_confirmed": {
                    "type": "boolean",
                    "description": "tier=deep 时必须为 true；每次 start 都要重新确认"
                },
                "run_id": {
                    "type": "string",
                    "description": "action=status/cancel/confirm 时的 run ID"
                },
                "token": {
                    "type": "string",
                    "description": "action=confirm 时的确认令牌，取自 pending.token"
                },
                "after": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "action=status 时只返回序号大于该值的事件"
                },
                "wait": {
                    "type": "boolean",
                    "description": "action=start 时是否等待到结束或待确认，默认 true"
                },
                "timeout": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_WAIT_SECS,
                    "description": "action=start 的等待秒数，默认 120"
                }
            },
            "required": ["action"]
        }
    })
}

/// 分发一次 `tools/call`。
pub async fn call_tool(
    state: &TeamserverState,
    client_ip: SocketAddr,
    identity: &ApiIdentity,
    credential: &SessionCredential,
    params: &Value,
    mcp_servers: &[McpServerConfig],
) -> Result<Value, RpcFailure> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcFailure::invalid_params("tools/call 缺少 name"))?;
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => return Err(RpcFailure::invalid_params("tools/call 的 arguments 必须是对象")),
    };

    // 内置执行类工具与外部 `mcp.*` 工具共用一个入口：
    // 直连 MCP 的调用同样遵守发起者角色，不能比 REST 路径更宽松。
    let is_exec_surface =
        name == TOOL_AGENT_EXEC || name == TOOL_FILE_TRANSFER || name.starts_with(MCP_TOOL_PREFIX);
    if is_exec_surface {
        let api = session_api(state, client_ip, credential.clone());
        let context = ToolContext::new(
            &identity.key_id,
            identity.role,
            // MCP 面不暴露 result_read，这里只提供配置位，取默认分页。
            crate::ai::results::DEFAULT_PAGE_BYTES,
        );
        return Ok(outcome_to_json(
            tools::call(&api, &context, name, &arguments, mcp_servers).await,
        ));
    }

    match name {
        TOOL_RUN_TASK => {
            Ok(match run_task(state, identity, credential, client_ip, &arguments).await {
                Ok(value) => value,
                Err(error) => tool_error_to_json(&error),
            })
        }
        other => Err(RpcFailure::invalid_params(format!("未知工具 `{other}`"))),
    }
}

/// 把工具结果转换成 MCP 的 `tools/call` 结果。
fn outcome_to_json(result: Result<crate::ai::types::ToolOutcome, ToolError>) -> Value {
    match result {
        Ok(outcome) => json!({
            "content": content_to_json(&outcome),
            "structuredContent": outcome.structured,
            "isError": false,
        }),
        Err(error) => tool_error_to_json(&error),
    }
}

/// 把工具错误转换成 `isError: true` 的结果。
fn tool_error_to_json(error: &ToolError) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": format!("{}: {}", error.code, error.message),
        }],
        "isError": true,
    })
}

/// 处理 `run_task`。
async fn run_task(
    state: &TeamserverState,
    identity: &ApiIdentity,
    credential: &SessionCredential,
    client_ip: SocketAddr,
    arguments: &Value,
) -> Result<Value, ToolError> {
    let action = arguments.get("action").and_then(Value::as_str).unwrap_or("");
    let ai = state.api.ai_runtime();

    match action {
        ACTION_START => {
            let instruction =
                arguments.get("instruction").and_then(Value::as_str).map(str::trim).unwrap_or("");
            if instruction.is_empty() {
                return Err(ToolError::invalid("action=start 需要非空的 instruction"));
            }
            let session_id = arguments.get("session_id").and_then(Value::as_str).map(str::to_owned);
            let provider = arguments.get("provider").and_then(Value::as_str).map(str::to_owned);
            let model = arguments.get("model").and_then(Value::as_str).map(str::to_owned);
            // 预算档位：显式传入即校验，拼错要立刻报错而不是静默回落。
            let tier = match arguments.get("tier").and_then(Value::as_str) {
                Some(raw) => match BudgetTier::parse(raw) {
                    Some(tier) => Some(tier),
                    None => {
                        return Err(ToolError::invalid(format!(
                            "未知预算档位 `{raw}`，只支持 standard/extended/deep"
                        )));
                    }
                },
                None => None,
            };
            let deep_confirmed =
                arguments.get("deep_confirmed").and_then(Value::as_bool).unwrap_or(false);
            let api = session_api(state, client_ip, credential.clone());
            let snapshot = ai
                .start(
                    instruction.to_owned(),
                    identity.key_id.clone(),
                    identity.role,
                    StartRequestOptions { session_id, provider, model, tier, deep_confirmed },
                    api,
                )
                .await
                .map_err(ai_error)?;

            let wait = arguments.get("wait").and_then(Value::as_bool).unwrap_or(true);
            let timeout = arguments
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_WAIT_SECS)
                .clamp(1, MAX_WAIT_SECS);
            if !wait || snapshot.status.is_terminal() {
                return Ok(snapshot_to_json(snapshot));
            }

            let snapshot = wait_for_run(
                ai.as_ref(),
                &snapshot.run_id,
                &identity.key_id,
                Duration::from_secs(timeout),
            )
            .await?;
            Ok(snapshot_to_json(snapshot))
        }
        ACTION_STATUS => {
            let run_id = require_run_id(arguments)?;
            let after = arguments.get("after").and_then(Value::as_u64);
            let snapshot = ai.snapshot(run_id, &identity.key_id, after).await.map_err(ai_error)?;
            Ok(snapshot_to_json(snapshot))
        }
        ACTION_CANCEL => {
            let run_id = require_run_id(arguments)?;
            let snapshot = ai.cancel(run_id, &identity.key_id).await.map_err(ai_error)?;
            Ok(snapshot_to_json(snapshot))
        }
        ACTION_CONFIRM => {
            let run_id = require_run_id(arguments)?;
            let token = arguments
                .get("token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .ok_or_else(|| ToolError::invalid("action=confirm 需要 token"))?;
            let snapshot =
                ai.confirm(run_id, &identity.key_id, token, false).await.map_err(ai_error)?;
            Ok(snapshot_to_json(snapshot))
        }
        other => Err(ToolError::invalid(format!(
            "未知 action `{other}`，只支持 start/status/cancel/confirm"
        ))),
    }
}

/// 读取必填的 `run_id`。
fn require_run_id(arguments: &Value) -> Result<&str, ToolError> {
    arguments
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|run_id| !run_id.is_empty())
        .ok_or_else(|| ToolError::invalid("该 action 需要 run_id"))
}

/// 轮询直到 run 结束、进入待确认状态或超时。
///
/// 超时不是错误：返回当前快照，调用方用 `status` 继续查即可。
async fn wait_for_run(
    ai: &AiRuntime,
    run_id: &str,
    operator: &str,
    timeout: Duration,
) -> Result<RunSnapshot, ToolError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let snapshot = ai.snapshot(run_id, operator, None).await.map_err(ai_error)?;
        if snapshot.status.is_terminal() || snapshot.status == RunStatus::AwaitingApproval {
            return Ok(snapshot);
        }
        if tokio::time::Instant::now() >= deadline {
            warn!(run_id, timeout_secs = timeout.as_secs(), "MCP run_task 等待超时，返回当前进度");
            return Ok(snapshot);
        }
        tokio::time::sleep(RUN_POLL_INTERVAL).await;
    }
}

/// 把 run 快照转换成 MCP 工具结果。
fn snapshot_to_json(snapshot: RunSnapshot) -> Value {
    let failed = snapshot.status == RunStatus::Failed;
    let text = serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".to_owned());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": snapshot,
        "isError": failed,
    })
}

/// 把 AI 运行错误映射成稳定的工具错误码。
fn ai_error(error: crate::ai::AiRunError) -> ToolError {
    use crate::ai::AiRunError;

    let code = match &error {
        AiRunError::Disabled(_) => "AI_DISABLED",
        AiRunError::UnknownProvider(_) => "AI_UNKNOWN_PROVIDER",
        AiRunError::UnknownModel { .. } => "AI_UNKNOWN_MODEL",
        AiRunError::NotFound => "RUN_NOT_FOUND",
        AiRunError::Forbidden => "RUN_FORBIDDEN",
        AiRunError::InvalidState(_) => "INVALID_RUN_STATE",
        AiRunError::InvalidToken => "INVALID_CONFIRM_TOKEN",
        AiRunError::InvalidSessionId(_) => "INVALID_SESSION_ID",
        AiRunError::InvalidTier(_) => "INVALID_TIER",
        AiRunError::DeepNotConfirmed => "DEEP_NOT_CONFIRMED",
        AiRunError::BudgetPreExceeded { .. } => "AI_BUDGET_EXCEEDED",
        AiRunError::InvalidTransition { .. } => "INVALID_TRANSITION",
        AiRunError::Internal(_) => "AI_INTERNAL",
    };
    ToolError::new(code, error.to_string())
}

/// 构造绑定当前调用身份的进程内 REST 客户端。
fn session_api(
    state: &TeamserverState,
    client_ip: SocketAddr,
    credential: SessionCredential,
) -> SessionApi {
    let router = api_routes(state.api.clone().with_auth_service(state.auth.clone()))
        .with_state(state.clone());
    SessionApi::new(router, client_ip, credential)
}

/// 返回 `resources/list`。
pub fn resource_list() -> Value {
    json!({
        "resources": [{
            "uri": RESOURCE_AGENTS,
            "name": "agents",
            "title": "在线 agent 列表",
            "description": "当前已上线 agent 的完整信息（ID、主机名、用户名、操作系统、进程）。",
            "mimeType": "application/json",
        }]
    })
}

/// 返回 `resources/templates/list`。
pub fn resource_templates() -> Value {
    json!({
        "resourceTemplates": [{
            "uriTemplate": "ai://runs/{runId}",
            "name": "ai_run",
            "title": "AI run 快照",
            "description": "按 run_id 读取内置 AI 的状态、输出与事件。",
            "mimeType": "application/json",
        }]
    })
}

/// 处理 `resources/read`。
pub async fn read_resource(
    state: &TeamserverState,
    identity: &ApiIdentity,
    client_ip: SocketAddr,
    credential: &SessionCredential,
    params: &Value,
) -> Result<Value, RpcFailure> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcFailure::invalid_params("resources/read 缺少 uri"))?;

    if uri == RESOURCE_AGENTS {
        let api = session_api(state, client_ip, credential.clone());
        let data = api
            .call("agent.list", &json!({}))
            .await
            .map_err(|error| RpcFailure::internal(error.to_string()))?;
        return Ok(resource_contents(uri, &data));
    }

    if let Some(run_id) = uri.strip_prefix(RESOURCE_AI_RUN_PREFIX) {
        if run_id.is_empty() {
            return Err(RpcFailure::resource_not_found("ai://runs/ 后面缺少 run_id"));
        }
        let snapshot = state
            .api
            .ai_runtime()
            .snapshot(run_id, &identity.key_id, None)
            .await
            .map_err(|error| RpcFailure::resource_not_found(error.to_string()))?;
        let data = serde_json::to_value(&snapshot)
            .map_err(|error| RpcFailure::internal(error.to_string()))?;
        return Ok(resource_contents(uri, &data));
    }

    Err(RpcFailure::resource_not_found(format!("未知资源 `{uri}`")))
}

/// 把 JSON 数据包成 `resources/read` 的 contents 数组。
fn resource_contents(uri: &str, data: &Value) -> Value {
    let text = serde_json::to_string_pretty(data).unwrap_or_else(|_| "null".to_owned());
    json!({
        "contents": [{
            "uri": uri,
            "mimeType": "application/json",
            "text": text,
        }]
    })
}
