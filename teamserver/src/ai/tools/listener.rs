//! `listener_control`：启动或停止监听器。

use serde_json::{Value, json};

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::Args;

/// 启动动作关键字。
const ACTION_START: &str = "start";
/// 停止动作关键字。
const ACTION_STOP: &str = "stop";

/// 执行一次监听器启停。
pub async fn run(api: &SessionApi, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let name = reader.required_str("name")?;
    let action = reader.required_str("action")?;

    let cmd = match action {
        ACTION_START => "listener.start",
        ACTION_STOP => "listener.stop",
        other => {
            return Err(ToolError::invalid(format!("action 只能是 start 或 stop，收到 {other:?}")));
        }
    };

    let data = api.call(cmd, &json!({ "name": name })).await?;

    Ok(ToolOutcome::text(json!({
        "name": name,
        "action": action,
        "result": data,
    })))
}
