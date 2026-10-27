//! `agent_kill`：注销 agent。

use serde_json::{Value, json};

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::Args;

/// 执行一次注销。
pub async fn run(api: &SessionApi, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;

    let data = api.call("agent.kill", &json!({ "id": agent })).await?;

    Ok(ToolOutcome::text(json!({
        "agent": agent,
        "result": data,
    })))
}
