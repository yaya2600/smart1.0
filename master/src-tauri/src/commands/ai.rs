//! AI 命令层（P3 · 3b-5 / 3d-3b）：`ai_run` / `ai_cancel` 直调进程内 `AiRuntime`。
//!
//! 前端契约（唯一来源 `master/src/lib/ai/runApi.ts`）把 6 个动作压在一个命令里：
//! 没有 `action` 字段时表示「启动对话」，其余动作由顶层 `action` 分派。
//! 启动入参沿用旧 POST body 的键名（`instruction` / `session_id` / `provider` /
//! `model`，缺省显式送 `null`），动作入参则是 `runId` / `callId` 这样的 camelCase，
//! 两套键风格混在同一份扁平 JSON 里。
//!
//! 正因如此，本命令不逐个声明形参：Tauri 的形参解析会把 `run_id` 自动映射成
//! `runId`，而 `session_id` 会被映射成 `sessionId`，与前端真实发送的 `session_id`
//! 对不上。改成整包读取 `Request` 的 JSON 体，再按两套键名分别取值，契约不需要
//! 任何一边让步。
//!
//! 文本增量不进命令返回值，走 `ai:token` 事件推送；快照本身已包含本轮此前的事件，
//! 因此订阅晚于首包丢掉的增量不会影响界面最终状态。
//!
//! 本文件只留命令面与动作分派；入参解析、错误映射见 [`params`]，
//! 流式 token 桥见 [`token_bridge`]。

mod params;
mod token_bridge;

use std::sync::Arc;

use serde_json::{Value, json};
use smartlink_app::Core;
use smartlink_core::ai::run::{AttachedContext, StartRequestOptions};
use tauri::State;

use super::dispatcher;
use params::{
    optional_text, parse_resolution, pick_str, pick_u64, request_json, required_run_id,
    snapshot_value, tool_call_views,
};
// 知识库命令也要用同一套错误映射；params 仍是私有模块，只向上暴露这一个函数。
pub(crate) use params::ai_command_error;
use token_bridge::spawn_token_bridge;

/// 单机单用户模式下所有 run 的唯一操作员标识。
///
/// v2 没有登录与 RBAC，`AiRuntime` 仍要求 operator 做归属校验；
/// 固定成常量后，取消、恢复两条路径天然属于同一个人。
pub(crate) const SINGLE_OPERATOR: &str = "local";

/// 动作名：读取 AI 可用性与供应商目录。
const ACTION_STATUS: &str = "status";
/// 动作名：按 runId 取快照，可按 after 增量取事件。
const ACTION_GET: &str = "get";
/// 动作名：把挂起的 run 恢复成新 run。
const ACTION_RESUME: &str = "resume";
/// 动作名：列出需要人工处置的工具调用。
const ACTION_TOOL_CALLS: &str = "tool_calls";
/// 动作名：人工处置一条工具调用。
const ACTION_TOOL_CALL_RESOLVE: &str = "tool_call_resolve";

/// AI 命令统一入口。
///
/// 无 `action` → 启动；有 `action` → 按动作分派。返回值统一是 JSON：
/// 快照、状态视图或 `{ run_id, calls }`，由前端按动作自行解释。
#[tauri::command]
pub async fn ai_run(
    state: State<'_, Arc<Core>>,
    app: tauri::AppHandle,
    request: tauri::ipc::Request<'_>,
) -> Result<Value, String> {
    let body = request_json(request.body())?;
    match pick_str(&body, &["action"]) {
        None => start_run(state, app, &body).await,
        Some(action) => dispatch_action(state, app, &body, &action).await,
    }
}

/// 取消一次 run；这里连模型调用一起停掉。
#[tauri::command]
pub async fn ai_cancel(state: State<'_, Arc<Core>>, run_id: String) -> Result<Value, String> {
    let run_id = run_id.trim().to_owned();
    if run_id.is_empty() {
        return Err("INVALID_ARGS: 缺少 runId".to_owned());
    }
    let snapshot = state.ai.cancel(&run_id, SINGLE_OPERATOR).await.map_err(ai_command_error)?;
    snapshot_value(snapshot)
}

/// 启动一次 run，并在拿到 runId 后挂上 token 桥。
async fn start_run(
    state: State<'_, Arc<Core>>,
    app: tauri::AppHandle,
    body: &Value,
) -> Result<Value, String> {
    let instruction = pick_str(body, &["instruction"])
        .ok_or_else(|| "INVALID_ARGS: 缺少 instruction".to_owned())?;
    // 界面聚焦对象：两个键名都收，前端启动入参沿用旧 POST body 的 snake_case，
    // 动作入参是 camelCase，这里两种拼法都认。
    let attached_context: Vec<AttachedContext> = ["attached_context", "attachedContext"]
        .iter()
        .find_map(|key| body.get(key))
        .and_then(|value| match serde_json::from_value::<Vec<AttachedContext>>(value.clone()) {
            Ok(items) => Some(items),
            Err(error) => {
                // 解析失败按没有上下文处理：这是可选装饰，不能让对话本身挂掉。
                tracing::warn!(%error, "attached_context 解析失败，按空处理");
                None
            }
        })
        .unwrap_or_default()
        .into_iter()
        // 空 label 已在前端被当作清除信号，这里再兜一层，保证不会拼出空条目。
        .filter(|item| !item.label.trim().is_empty())
        .collect();
    // 前端只暴露会话、供应商、模型与聚焦上下文四项；档位跟随 profile 的 ContextTier，不在这里单独传 tier。
    let options = StartRequestOptions {
        session_id: optional_text(body, "session_id"),
        provider: optional_text(body, "provider"),
        model: optional_text(body, "model"),
        tier: None,
        deep_confirmed: false,
        attached_context,
    };
    // spawn 内不能持 `State`，先把句柄克隆出来。
    let core: Arc<Core> = Arc::clone(state.inner());
    let dispatch = dispatcher(state.inner());
    let snapshot = state
        .ai
        .start(instruction, SINGLE_OPERATOR.to_owned(), options, dispatch)
        .await
        .map_err(ai_command_error)?;
    spawn_token_bridge(app, core, snapshot.run_id.clone());
    snapshot_value(snapshot)
}

/// 按顶层 `action` 分派；未知动作一律按参数错误返回。
async fn dispatch_action(
    state: State<'_, Arc<Core>>,
    app: tauri::AppHandle,
    body: &Value,
    action: &str,
) -> Result<Value, String> {
    if action == ACTION_STATUS {
        return serde_json::to_value(state.ai.status_view())
            .map_err(|error| format!("AI_INTERNAL: 状态序列化失败：{error}"));
    }
    if action == ACTION_GET {
        let run_id = required_run_id(body)?;
        let after = pick_u64(body, &["after"]);
        let snapshot =
            state.ai.snapshot(&run_id, SINGLE_OPERATOR, after).await.map_err(ai_command_error)?;
        return snapshot_value(snapshot);
    }
    if action == ACTION_RESUME {
        let run_id = required_run_id(body)?;
        let core: Arc<Core> = Arc::clone(state.inner());
        let dispatch = dispatcher(state.inner());
        // 恢复会新建一次 run，后续 token 来自新 runId。
        let snapshot =
            state.ai.resume(&run_id, SINGLE_OPERATOR, dispatch).await.map_err(ai_command_error)?;
        spawn_token_bridge(app, core, snapshot.run_id.clone());
        return snapshot_value(snapshot);
    }
    if action == ACTION_TOOL_CALLS {
        let run_id = required_run_id(body)?;
        let records = state
            .ai
            .unresolved_tool_calls(&run_id, SINGLE_OPERATOR)
            .await
            .map_err(ai_command_error)?;
        return Ok(json!({ "run_id": run_id, "calls": tool_call_views(&records) }));
    }
    if action == ACTION_TOOL_CALL_RESOLVE {
        let run_id = required_run_id(body)?;
        let call_id = pick_str(body, &["callId", "call_id"])
            .ok_or_else(|| "INVALID_ARGS: 缺少 callId".to_owned())?;
        let retry = parse_resolution(pick_str(body, &["resolution"]).as_deref())?;
        let records = state
            .ai
            .resolve_tool_call(&run_id, SINGLE_OPERATOR, &call_id, retry)
            .await
            .map_err(ai_command_error)?;
        return Ok(json!({ "run_id": run_id, "calls": tool_call_views(&records) }));
    }
    Err(format!("INVALID_ARGS: 未知 action：{action}"))
}
