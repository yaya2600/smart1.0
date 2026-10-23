//! 2590（`CommandScreenStream`）回调处理：解析帧头并送入独立帧通道。
//!
//! 与 2510 截图严格隔离：**不写 SQLite loot 表，不广播 `LootNew` /
//! `AgentResponse`**。每帧 80 KiB 左右，写库会把 teamserver 拖垮，
//! 设计说明见 `docs/SCREEN-STREAM-PROTOCOL.md` §2。

use red_cell_common::demon::ScreenFrame;

use super::CommandDispatchError;
use crate::screen_stream::ScreenFrameHub;

/// 处理一个 2590 回调。
///
/// 返回值恒为 `Ok(None)`：屏幕流是单向推送，agent 不需要应用层应答。
/// 坏帧按协议「整包丢弃并计数」，不返回错误，避免单个坏包中断回调链路。
pub async fn handle_screen_stream_callback(
    hub: &ScreenFrameHub,
    agent_id: u32,
    _request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    match ScreenFrame::decode(payload) {
        Ok(frame) => {
            hub.ingest(agent_id, frame);
        }
        Err(error) => {
            hub.record_malformed(agent_id);
            tracing::debug!(%agent_id, %error, "discarding malformed screen frame");
        }
    }
    Ok(None)
}
