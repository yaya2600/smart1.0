//! 2600（`CommandInput`）回调处理：只记录回执，不做任何副作用。
//!
//! 输入注入是「客户端 → 服务端 → agent」的单向下发链路，见
//! `docs/refactor/PLAN-V2-COMPLETE.md` §11.22。视频流的反向控制**不经过**
//! 屏幕 UDP 通道（`common/src/screen/channel.rs` 已明确），而是走普通
//! Demon 任务通道下发 2600 批次。
//!
//! 本模块的职责边界：
//! - **不写 SQLite**：62.5 Hz 级的高频动作没有审计价值，写库只会拖慢主循环。
//! - **不发 `DomainEvent`**：前端不需要逐条确认，落点由本地光标位置决定。
//! - **不返回错误**：单个坏回执不应中断整条回调链路。
//!
//! 因此返回值恒为 `Ok(None)`，agent 无需应用层应答。

use super::CommandDispatchError;

/// 处理一个 2600 回调。
///
/// 正常情况下 agent 只回一个空包（表示批次已消费）；若带回非空数据，
/// 说明对端实现与协议不一致，这里只告警不抛错，便于线上排查。
///
/// 参数：
/// - `agent_id`：回执来源会话编号，仅用于日志定位。
/// - `request_id`：下发时的请求编号，仅用于日志定位。
/// - `payload`：回执正文，按协议应为空。
pub async fn handle_screen_input_callback(
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    // 空回执是常态：输入批次属于「发了就算」的指令，不要求逐条确认。
    if payload.is_empty() {
        tracing::debug!(%agent_id, %request_id, "screen input batch acknowledged");
    } else {
        // 非空回执保留字节数，方便判断对端是把批次原样回了还是回了错误文本。
        tracing::warn!(
            %agent_id,
            %request_id,
            bytes = payload.len(),
            "unexpected 2600 callback payload"
        );
    }
    Ok(None)
}
#[cfg(test)]
mod tests {
    use super::handle_screen_input_callback;

    /// 空回执是正常路径：应原样返回 `Ok(None)`，不产生错误。
    #[tokio::test]
    async fn empty_ack_returns_none() {
        let result = handle_screen_input_callback(7, 9, &[]).await;
        assert!(matches!(result, Ok(None)));
    }

    /// 非空回执只告警：仍返回 `Ok(None)`，把异常留给日志排查。
    #[tokio::test]
    async fn unexpected_payload_still_returns_none() {
        let result = handle_screen_input_callback(7, 9, &[0xDE, 0xAD]).await;
        assert!(matches!(result, Ok(None)));
    }
}
