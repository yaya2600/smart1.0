//! RDP 画面判定：给 `screen_plan` 的 `expect` 提供「画面变了没有」的读数。
//!
//! 单独成文件是因为 `remote.rs` 已到行数上限，新命令一律另起小文件。
//! 判定是纯读操作：不改连接状态，也不消费前端取帧游标。

use serde_json::{Value, json};

use smartlink_core::ai::types::ToolError;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteProtocol, RemoteSessionId};

use super::Core;

/// 读取一次画面判定：`reset = true` 记基准，`reset = false` 与基准比对。
///
/// 会话不存在返回 `NOT_FOUND`；不是 RDP 返回 `INVALID_ARGS`；还没收到第一帧时
/// 原样透出 `RDP_FRAME_PENDING`，调用方应当继续轮询而不是把步骤判死。
pub(super) fn rdp_probe(
    core: &Core,
    session_id: u64,
    reset: bool,
    rect: Option<(u16, u16, u16, u16)>,
) -> Result<Value, ToolError> {
    let info = core
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| ToolError::not_found(format!("远程会话 {session_id} 不存在")))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(ToolError::invalid("该会话不是 RDP，画面判定只服务图形桌面"));
    }
    let outcome = core
        .remote_rdp
        .probe(session_id, reset, rect)
        .map_err(|error| ToolError::api(error.code(), format!("读取 RDP 画面判定失败：{error}")))?;
    // 走 debug：`expect` 轮询很密，INFO 会被刷屏；排查时开 remote=debug 即可。
    tracing::debug!(
        target: REMOTE_LOG_TARGET,
        session_id,
        reset,
        baseline_sequence = outcome.baseline_sequence,
        sequence = outcome.sequence,
        changed_ratio = outcome.changed_ratio,
        changed = outcome.changed,
        "RDP 画面判定"
    );
    Ok(json!({
        "sessionId": session_id,
        "reset": reset,
        "baselineSequence": outcome.baseline_sequence,
        "sequence": outcome.sequence,
        "changedRatio": outcome.changed_ratio,
        "changed": outcome.changed,
    }))
}
