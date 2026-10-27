//! `agent_kill`：注销 agent。
//!
//! 三种语义对应服务端 `DELETE /agents/{id}` 的三种模式：
//! - `graceful`：只下发终止命令，等 agent 自己退出；
//! - `force`：下发终止命令后立即删除服务端记录；
//! - `deregister`：不下发命令，只删除服务端记录（离线 agent 专用）。
//!
//! 离线 agent 收不到终止命令，`graceful` 会让记录一直残留。因此默认模式
//! 下会先查一次列表：目标是离线状态时自动降级为 `deregister`，避免模型
//! 选错模式后「审计成功但列表一条没少」。

use serde_json::{Value, json};

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::Args;

/// 默认模式：只下发终止命令。
pub const MODE_GRACEFUL: &str = "graceful";
/// 强制模式：下发终止命令后立即删除服务端记录。
pub const MODE_FORCE: &str = "force";
/// 仅注销模式：不下发命令，只删除服务端记录。
pub const MODE_DEREGISTER: &str = "deregister";

/// 执行一次注销。
pub async fn run(api: &SessionApi, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;
    let requested = reader.optional_str("mode")?.unwrap_or(MODE_GRACEFUL);
    if !matches!(requested, MODE_GRACEFUL | MODE_FORCE | MODE_DEREGISTER) {
        return Err(ToolError::invalid(format!(
            "参数 `mode` 只能是 graceful / force / deregister，收到 {requested:?}"
        )));
    }

    // 只有 graceful 需要判断在线状态：force 与 deregister 本身就会删记录。
    // 查询失败（None）时保持原模式，不阻断注销。
    let auto_downgraded =
        requested == MODE_GRACEFUL && lookup_active(api, &agent).await == Some(false);
    let effective = if auto_downgraded { MODE_DEREGISTER } else { requested };

    let data = api.call("agent.kill", &json!({ "id": agent, "mode": effective })).await?;

    Ok(ToolOutcome::text(json!({
        "agent": agent,
        "mode_requested": requested,
        "mode_effective": effective,
        "auto_downgraded": auto_downgraded,
        "result": data,
    })))
}

/// 查询目标 agent 是否在线。
///
/// `AgentID` 在列表里是十进制数字，工具参数可能写成十六进制，统一转成
/// 8 位大写十六进制再比较。列表读取失败或找不到目标时返回 `None`。
async fn lookup_active(api: &SessionApi, agent_id: &str) -> Option<bool> {
    let list = api.call("agent.list", &json!({})).await.ok()?;
    let items = list.as_array()?;
    items.iter().find_map(|item| {
        let id = match item.get("AgentID") {
            Some(Value::Number(number)) => number.as_u64().map(|value| format!("{value:08X}")),
            Some(Value::String(text)) => Some(
                text.trim().trim_start_matches("0x").trim_start_matches("0X").to_ascii_uppercase(),
            ),
            _ => None,
        }?;
        if id != agent_id {
            return None;
        }
        item.get("Active").and_then(Value::as_bool)
    })
}
