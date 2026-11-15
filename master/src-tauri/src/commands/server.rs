//! 进程自检命令：运行状态与 profile 只读快照。
//!
//! v2 单进程后不再有 `/api/v1/health` 与 `/api/v1/profile` 两条 HTTP 接口，
//! 前端改为直调 `Arc<Core>`。dispatch 层 `status` / `profile` 返回的 JSON
//! 字段与旧接口完全同形，页面解析逻辑不需要改动。
//!
//! 本层只做参数折叠：两条命令都不接受参数，因此不读 `params`，
//! 业务取材（agent 计数、listener 状态、数据库探测、屏幕 UDP 端点）全部
//! 留在 `smartlink-app` 的 dispatch 层。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::State;

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：进程运行状态（等价旧 `GET /api/v1/health`）。
const SESSION_STATUS: &str = "status";
/// 会话命令名：生效中的 profile 回显（等价旧 `GET /api/v1/profile`）。
const SESSION_PROFILE: &str = "profile";

/// 读取进程运行状态。
///
/// 返回体字段：`status` / `uptime_secs` / `agents` / `listeners` / `database` /
/// `subsystem_errors` / `screen_udp_port` / `screen_udp_host`，与前端
/// `ApiHealth`（`master/src/lib/sessionMapper.ts`）保持一致。
#[tauri::command]
pub async fn server_health(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_STATUS, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 读取生效中的 profile 快照。
///
/// 只回显非敏感字段：profile 路径、绑定地址与端口、HTTP listener 摘要、
/// Demon 默认参数；密钥类字段本来就不在 `core.cfg` 的这几个结构里。
#[tauri::command]
pub async fn server_profile(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_PROFILE, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 两条自检命令共用的会话命令名，仅用于单测固定与 dispatch 层的契约。
#[cfg(test)]
fn command_names() -> [&'static str; 2] {
    [SESSION_STATUS, SESSION_PROFILE]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_match_dispatch_layer() {
        // 名字写错时前端只会收到 "NOT_FOUND: 未知会话命令"，排查成本很高，
        // 所以把两个名字钉在单测里。
        assert_eq!(command_names(), ["status", "profile"]);
    }
}
