//! KCP lane 上的完整消息派发。
//!
//! 2515（文件下载分段）/ 2530（文件传输）/ 2560（内存文件）/ 2600（输入回执）
//! 在 KCP 上走「通道头 + 原生回调体」：通道头是一个 u32 小端通道号，后面跟的
//! 字节与 TCP 回调路径里
//! 的 `payload` 完全一致。本模块只做拆头与转交，不重新解释业务字段——所有
//! 解析都复用原生 handler，保证两条路径的落库与广播结果一致。
//!
//! 为什么不在这里做分片：`KcpSession::recv()` 返回的已经是按 `frg` 重组后的
//! 完整消息，再切一刀只会把同一份重组逻辑写两遍。

use thiserror::Error;

use crate::dispatch::{
    PAYLOAD_ENDIAN, PayloadEndian, handle_filesystem_callback, handle_mem_file_callback,
    handle_screen_input_callback, handle_transfer_callback,
};
use crate::screen_udp::KcpDataPlane;

/// 通道头长度：一个 u32 小端通道号。
const KCP_CHANNEL_HEADER_LEN: usize = 4;

/// 通道号：2515 文件下载分段原生回调体（CommandFs/Download 的 open/write/close）。
///
/// 2530 的 List 回执不带文件内容，真正传文件的是 FS 下载状态机；两者分开
/// 编号，避免同一通道里混两种首字段语义（2530 首字段是 transfer 子命令，
/// 2515 首字段是 filesystem 子命令）。
pub(crate) const KCP_CHAN_FS_DOWNLOAD: u32 = 2515;

/// 通道号：2530 文件传输原生回调体。
pub(crate) const KCP_CHAN_TRANSFER: u32 = 2530;

/// 通道号：2560 内存文件原生回调体。
pub(crate) const KCP_CHAN_MEMFILE: u32 = 2560;

/// 通道号：2600 输入回执。
pub(crate) const KCP_CHAN_SCREEN_INPUT: u32 = 2600;

/// KCP 通道消息的拆头错误。
#[derive(Debug, Error)]
pub(crate) enum KcpChannelMessageError {
    /// 消息短于通道头，拿不出通道号。
    #[error("kcp channel message too short: actual {actual} bytes")]
    TooShort {
        /// 实际字节数。
        actual: usize,
    },
    /// 通道号不在已知集合里。
    #[error("unknown kcp channel {channel}")]
    UnknownChannel {
        /// 拆出来的通道号。
        channel: u32,
    },
}

/// 拆出通道号与通道正文。
///
/// 只认三个已接入的通道：未登记通道返回错误而不是静默丢弃，让版本不一致在
/// 日志里立刻可见。
pub(crate) fn split_kcp_channel_message(
    message: &[u8],
) -> Result<(u32, &[u8]), KcpChannelMessageError> {
    let Some(head) = message.get(..KCP_CHANNEL_HEADER_LEN) else {
        return Err(KcpChannelMessageError::TooShort { actual: message.len() });
    };
    let channel = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    match channel {
        KCP_CHAN_FS_DOWNLOAD | KCP_CHAN_TRANSFER | KCP_CHAN_MEMFILE | KCP_CHAN_SCREEN_INPUT => {
            Ok((channel, &message[KCP_CHANNEL_HEADER_LEN..]))
        }
        _ => Err(KcpChannelMessageError::UnknownChannel { channel }),
    }
}

/// 把一条 KCP 完整消息转交给对应原生命令 handler。
///
/// `request_id` 固定填 0：KCP 通道头里没有这个字段，回调体本身也不带；原生
/// handler 只把它用于日志与事件附带字段，填 0 不影响落库结果。该偏差记在
/// PLAN 11.70。
///
/// 没有数据面（例如单测里直接调 `handle_datagram`）时只告警丢弃：宁可少一条
/// 回执，也不要为了一条 lane 把屏幕 UDP 主循环打挂。
pub(crate) async fn dispatch_kcp_message(
    data_plane: Option<&KcpDataPlane>,
    agent_id: u32,
    message: &[u8],
) {
    let Some(plane) = data_plane else {
        tracing::warn!(%agent_id, bytes = message.len(), "kcp lane has no data plane; message dropped");
        return;
    };

    let (channel, payload) = match split_kcp_channel_message(message) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(%agent_id, bytes = message.len(), %error, "kcp lane message rejected");
            return;
        }
    };

    // KCP 通道只由 Rust agent 使用，字段一律小端；显式切回 Le，避免被外层
    // Archon 的 Be 作用域读反。
    let request_id = 0_u32;
    let result = match channel {
        KCP_CHAN_FS_DOWNLOAD => {
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    handle_filesystem_callback(
                        &plane.registry,
                        &plane.database,
                        &plane.events,
                        &plane.downloads,
                        agent_id,
                        request_id,
                        payload,
                    ),
                )
                .await
        }
        KCP_CHAN_TRANSFER => {
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    handle_transfer_callback(
                        &plane.events,
                        &plane.downloads,
                        agent_id,
                        request_id,
                        payload,
                    ),
                )
                .await
        }
        KCP_CHAN_MEMFILE => {
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    handle_mem_file_callback(&plane.events, agent_id, request_id, payload),
                )
                .await
        }
        KCP_CHAN_SCREEN_INPUT => {
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    handle_screen_input_callback(agent_id, request_id, payload),
                )
                .await
        }
        // `split_kcp_channel_message` 已经挡住了其它通道号，这里只是为了
        // 让 match 穷尽；走到这里说明两处常量表不一致。
        other => {
            tracing::warn!(%agent_id, channel = other, "kcp lane channel table mismatch");
            return;
        }
    };

    match result {
        Ok(_) => {
            tracing::info!(%agent_id, channel, bytes = payload.len(), "kcp lane message dispatched");
        }
        Err(error) => {
            tracing::warn!(%agent_id, channel, %error, "kcp lane handler failed");
        }
    }
}
