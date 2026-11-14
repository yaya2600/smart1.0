//! agent 业务命令：执行、详情、任务状态、列表、注销。

use serde_json::Value;
use smartlink_core::ai::tools::runtime::AgentKillMode;
use smartlink_core::ai::types::ToolError;

use super::Core;

/// 向 agent 下发命令；`wait=true` 时轮询到输出或超时。
pub(super) async fn exec(
    _core: &Core,
    _agent_id: &str,
    _command: &str,
    _command_id: Option<&str>,
    _wait: bool,
    _timeout_secs: u64,
) -> Result<Value, ToolError> {
    Err(ToolError::api("NOT_IMPLEMENTED", "agent.exec 尚未迁入"))
}

/// 返回单个 agent 的详情。
pub(super) async fn show(_core: &Core, _agent_id: &str) -> Result<Value, ToolError> {
    Err(ToolError::api("NOT_IMPLEMENTED", "agent.show 尚未迁入"))
}

/// 返回任务派发上下文与已收到的应答。
pub(super) async fn task_status(
    _core: &Core,
    _agent_id: &str,
    _task_id: &str,
) -> Result<Value, ToolError> {
    Err(ToolError::api("NOT_IMPLEMENTED", "agent.task_status 尚未迁入"))
}

/// 返回全部 agent 记录的数组。
pub(super) async fn list(_core: &Core) -> Result<Value, ToolError> {
    Err(ToolError::api("NOT_IMPLEMENTED", "agent.list 尚未迁入"))
}

/// 按模式注销 agent。
pub(super) async fn kill(
    _core: &Core,
    _agent_id: &str,
    _mode: AgentKillMode,
) -> Result<Value, ToolError> {
    Err(ToolError::api("NOT_IMPLEMENTED", "agent.kill 尚未迁入"))
}
