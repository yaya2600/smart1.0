//! payload 域命令：构建提交与列表。
//!
//! 前端契约来自 `master/src/lib/commands.ts`：
//! - `payload_build` 透传构建参数（`listener` / `arch` / `format` / `agent` /
//!   `sleep` / `amsiEtw`）；
//! - `payload_list` 无参数。
//!
//! `smartlink-app` 的 `payload.build` 只认 snake_case 键（`amsi_etw`），
//! 所以本层负责把 Tauri 的 camelCase 形参重新组装成 dispatch 参数；
//! 校验顺序、构建流水线与落库全部留在 app / core。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::CoreCommand;
use tauri::State;

use super::{dispatcher, to_command_error};

/// 会话命令名：提交 payload 构建任务。
const SESSION_PAYLOAD_BUILD: &str = "payload.build";
/// 会话命令名：列出已构建完成的 payload。
const SESSION_PAYLOAD_LIST: &str = "payload.list";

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
/// built_at / size_bytes），与旧 REST 的 `PayloadSummary` 同形。
#[tauri::command]
pub async fn payload_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(session_command(SESSION_PAYLOAD_LIST, Map::new()))
        .await
        .map_err(to_command_error)
}

/// 组装一条会话命令；参数统一放在 JSON 对象里。
fn session_command(name: &str, params: Map<String, Value>) -> CoreCommand {
    CoreCommand::SessionCommand { command: name.to_owned(), params: Value::Object(params) }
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
}
