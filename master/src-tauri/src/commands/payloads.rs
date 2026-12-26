//! payload 域命令：构建提交、已构建列表、任务查询与能力探测。
//!
//! 前端契约来自 `master/src/lib/commands.ts`：
//! - `payload_build` 透传构建参数（`listener` / `arch` / `format` / `agent` /
//!   `sleep`）；
//! - `payload_list` 无参数；
//! - `payload_job` 按 `jobId` 查询构建任务状态；
//! - `payload_capabilities` 无参数，返回本机可构建的平台。
//!
//! 四个命令都直调 `Core` 上的强类型 payload Service，不再经过 JSON 参数拼装
//! 与字符串路由；校验顺序、构建流水线与落库全部留在 `smartlink-app`。
//! Specter 的 AMSI/ETW 方式已在构建期固定，这里不再透传该参数。

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use smartlink_app::Core;
use tauri::State;

use super::to_command_error;

/// 回包序列化失败的错误码，与 app 派发层口径一致。
const SERIALIZE_FAILED_CODE: &str = "SERIALIZE_FAILED";

/// 提交构建任务。
///
/// 可选参数缺省时传 `None`，交给 core 用默认值（agent 默认 specter，
/// sleep 走 profile 配置）；显式 `null` 与不传等价。
#[tauri::command]
pub async fn payload_build(
    state: State<'_, Arc<Core>>,
    listener: String,
    arch: String,
    format: String,
    agent: Option<String>,
    sleep: Option<u64>,
) -> Result<Value, String> {
    let accepted = state
        .payload_build(&listener, &arch, &format, agent.as_deref(), sleep)
        .await
        .map_err(to_command_error)?;
    command_json(&accepted)
}

/// 列出构建完成的 payload，返回裸数组（每项含 id / name / arch / format /
/// listener / built_at / size_bytes），与旧 REST 的 `PayloadSummary` 同形。
#[tauri::command]
pub async fn payload_list(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let items = state.payload_list().await.map_err(to_command_error)?;
    command_json(&items)
}

/// 查询一次构建任务的状态。
///
/// 返回 `{ job_id, status, agent_type, payload_id, size_bytes, error }`；
/// `payload_id` 只在任务完成时非空，前端据此判断是否已经可以下载。
#[tauri::command]
pub async fn payload_job(state: State<'_, Arc<Core>>, job_id: String) -> Result<Value, String> {
    let status = state.payload_job(&job_id).await.map_err(to_command_error)?;
    command_json(&status)
}

/// 探测当前构建能力：`{ phantom_buildable, platform }`。
///
/// Phantom 只能在 Linux 上交叉构建，前端用它决定是否需要禁用该选项。
#[tauri::command]
pub async fn payload_capabilities(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let capabilities = state.payload_capabilities();
    command_json(&capabilities)
}

/// 把强类型 service 回包序列化成前端可读的 JSON；失败只会来自结构实现错误。
fn command_json<T: Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value)
        .map_err(|error| format!("{SERIALIZE_FAILED_CODE}: 序列化 payload 回包失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 强类型回包经统一出口序列化后保持 snake_case 字段形状。
    #[test]
    fn command_json_preserves_snake_case_fields() {
        let value = command_json(&json!({ "job_id": "job-1", "size_bytes": 42 }))
            .expect("JSON 回包必须可序列化");
        assert_eq!(value["job_id"], json!("job-1"));
        assert_eq!(value["size_bytes"], json!(42));
    }
}
