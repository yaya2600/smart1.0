//! payload 域命令：构建提交、已构建列表、任务查询与能力探测。
//!
//! 前端契约来自 `master/src/lib/commands.ts`：
//! - `payload_build` 透传构建参数（`listener` / `arch` / `format` / `agent` /
//!   `sleep` / `amsiEtw`）；
//! - `payload_list` 无参数；
//! - `payload_job` 按 `jobId` 查询构建任务状态；
//! - `payload_capabilities` 无参数，返回本机可构建的平台。
//!
//! `smartlink-app` 的 `payload.build` 只认 snake_case 键（`amsi_etw`），
//! 所以本层负责把 Tauri 的 camelCase 形参重新组装成 dispatch 参数；
//! 校验顺序、构建流水线与落库全部留在 app / core。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::State;

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：提交 payload 构建任务。
const SESSION_PAYLOAD_BUILD: &str = "payload.build";
/// 会话命令名：列出已构建完成的 payload。
const SESSION_PAYLOAD_LIST: &str = "payload.list";
/// 会话命令名：按任务号查询构建状态。
const SESSION_PAYLOAD_JOB: &str = "payload.job";
/// 会话命令名：探测当前平台可构建的 agent 类型。
const SESSION_PAYLOAD_CAPABILITIES: &str = "payload.capabilities";

/// 提交构建任务。
///
/// 可选参数缺省时不写进参数对象，交给 core 用默认值（agent 默认 `demon`，
/// sleep 走 profile 配置）；显式写 `null` 与不写等价，避免把类型错误带进
/// 反序列化路径。
#[tauri::command]
pub async fn payload_build(
    state: State<'_, Arc<Core>>,
    listener: String,
    arch: String,
    format: String,
    agent: Option<String>,
    sleep: Option<u64>,
    amsi_etw: Option<String>,
) -> Result<Value, String> {
    let params = build_params(listener, arch, format, agent, sleep, amsi_etw);
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_BUILD, params))
        .await
        .map_err(to_command_error)
}

/// 列出构建完成的 payload，返回裸数组（每项含 id / name / arch / format /
/// listener / built_at / size_bytes），与旧 REST 的 `PayloadSummary` 同形。
#[tauri::command]
pub async fn payload_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_LIST, Map::new()))
        .await
        .map_err(to_command_error)
}

/// 查询一次构建任务的状态。
///
/// 返回 `{ job_id, status, agent_type, payload_id, size_bytes, error }`；
/// `payload_id` 只在任务完成时非空，前端据此判断是否已经可以下载。
#[tauri::command]
pub async fn payload_job(state: State<'_, Arc<Core>>, job_id: String) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_JOB, job_params(job_id)))
        .await
        .map_err(to_command_error)
}

/// 探测当前构建能力：`{ phantom_buildable, platform }`。
///
/// Phantom 只能在 Linux 上交叉构建，前端用它决定是否需要禁用该选项。
#[tauri::command]
pub async fn payload_capabilities(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_CAPABILITIES, Map::new()))
        .await
        .map_err(to_command_error)
}

/// 把命令形参折成 dispatch 层要求的 snake_case 参数对象。
///
/// 必填项原样放入；可选 `agent` / `sleep` / `amsi_etw` 只有 `Some` 时才写，
/// 保证「未指定」与「显式 null」在 core 侧得到同一套默认值。
fn build_params(
    listener: String,
    arch: String,
    format: String,
    agent: Option<String>,
    sleep: Option<u64>,
    amsi_etw: Option<String>,
) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("listener".to_owned(), Value::String(listener));
    params.insert("arch".to_owned(), Value::String(arch));
    params.insert("format".to_owned(), Value::String(format));
    if let Some(agent) = agent {
        params.insert("agent".to_owned(), Value::String(agent));
    }
    if let Some(sleep) = sleep {
        params.insert("sleep".to_owned(), Value::from(sleep));
    }
    if let Some(amsi_etw) = amsi_etw {
        params.insert("amsi_etw".to_owned(), Value::String(amsi_etw));
    }
    params
}

/// 折出 `payload.job` 的参数对象。
///
/// 任务号是必填字符串；空串不在这里拦截，core 会按「找不到任务」返回
/// `NOT_FOUND`，与旧 REST 的 404 语义一致。
fn job_params(job_id: String) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("job_id".to_owned(), Value::String(job_id));
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_fields_are_always_present() {
        let params =
            build_params("edge".to_owned(), "x64".to_owned(), "exe".to_owned(), None, None, None);
        assert_eq!(params.get("listener").and_then(Value::as_str), Some("edge"));
        assert_eq!(params.get("arch").and_then(Value::as_str), Some("x64"));
        assert_eq!(params.get("format").and_then(Value::as_str), Some("exe"));
        // 可选参数缺省时不落键，让 core 使用 profile 默认值。
        assert!(!params.contains_key("agent"));
        assert!(!params.contains_key("sleep"));
        assert!(!params.contains_key("amsi_etw"));
    }

    #[test]
    fn optional_fields_use_snake_case() {
        let params = build_params(
            "edge".to_owned(),
            "x64".to_owned(),
            "exe".to_owned(),
            Some("Phantom".to_owned()),
            Some(30),
            Some("patch".to_owned()),
        );
        assert_eq!(params.get("agent").and_then(Value::as_str), Some("Phantom"));
        assert_eq!(params.get("sleep").and_then(Value::as_u64), Some(30));
        // dispatch 层读的是 `amsi_etw`，这里必须完成 camelCase → snake_case 归一。
        assert_eq!(params.get("amsi_etw").and_then(Value::as_str), Some("patch"));
        assert!(!params.contains_key("amsiEtw"));
    }

    /// 任务号必填，且只能用 dispatch 认识的 `job_id` 键名。
    #[test]
    fn job_params_require_job_id() {
        let params = job_params("job-42".to_owned());
        assert_eq!(params.get("job_id").and_then(Value::as_str), Some("job-42"));
        assert!(!params.contains_key("jobId"));
        assert_eq!(params.len(), 1);
    }
}
