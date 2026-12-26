//! KCP lane 上的完整消息派发。
//!
//! 2515（文件下载分段）/ 2530（文件传输）/ 2560（内存文件）/ 2600（输入回执）
//! 在 KCP 上走「通道头 + 原生回调体」：通道头之后跟的字节与 TCP 回调路径里
//! 的 `payload` 完全一致。本模块只做拆头与转交，不重新解释业务字段——所有
//! 解析都复用原生 handler，保证两条路径的落库与广播结果一致。
//!
//! 通道头有两个版本，靠通道号最高位区分：
//! - v1：`[chan LE u32][payload]`，没有 request_id，一律按 0 处理；
//! - v2：`[chan | 0x8000_0000 LE u32][request_id LE u32][payload]`。
//!
//! v2 是补上 v1 缺失的 request_id：旧通道头没地方放它，下载回执统一记成
//! request 0，前端按 request 匹配时对不上（PLAN 11.91#1）。老 core 遇到 v2
//! 通道号会落 `UnknownChannel` 告警丢弃——不会误解析成其它通道，所以新旧
//! 混跑只丢回执、不串数据。
//!
//! 为什么不在这里做分片：`KcpSession::recv()` 返回的已经是按 `frg` 重组后的
//! 完整消息，再切一刀只会把同一份重组逻辑写两遍。

use thiserror::Error;

use crate::dispatch::{
    PAYLOAD_ENDIAN, PayloadEndian, handle_clipboard_callback, handle_filesystem_callback,
    handle_mem_file_callback, handle_screen_input_callback, handle_transfer_callback,
};
use crate::screen_udp::KcpDataPlane;

/// 通道头长度：一个 u32 小端通道号。
const KCP_CHANNEL_HEADER_LEN: usize = 4;

/// 通道头 v2 标志：通道号最高位置 1，表示后面还跟 4 字节 request_id。
///
/// 通道号实际取值只有 2515 / 2530 / 2560 / 2600，最高位永远是 0，置这一位
/// 不会和任何真实通道号冲突。改这里等于改线格式。
pub(crate) const KCP_CHANNEL_V2_FLAG: u32 = 0x8000_0000;

/// v2 通道头里 request_id 的长度（u32 小端）。
const KCP_CHANNEL_REQUEST_ID_LEN: usize = 4;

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

/// 通道号：2600 输入回执（上行）与键鼠输入批次（下行）。
pub const KCP_CHAN_SCREEN_INPUT: u32 = 2600;

/// 通道号：2605 静默 RTT 探针，仅用于触发 KCP ACK 采样实时往返时延，不落库不广播。
pub const KCP_CHAN_RTT_PROBE: u32 = 2605;

/// 通道号：2610 剪切板请求（下行）与响应（上行），实时走 UDP/KCP 替代 HTTP 轮询。
pub const KCP_CHAN_CLIPBOARD: u32 = 2610;

/// 通道号：2606 控制唤醒（仅下行），通知正在睡眠的 agent 立刻拉取 HTTP 任务。
pub const KCP_CHAN_CONTROL_WAKE: u32 = 2606;

/// 按 v2 通道头格式封装一条下行 KCP 消息：`[chan | V2_FLAG LE][request_id LE][payload]`。
pub(crate) fn encode_kcp_v2_channel_message(
    channel: u32,
    request_id: u32,
    payload: &[u8],
) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(KCP_CHANNEL_HEADER_LEN + KCP_CHANNEL_REQUEST_ID_LEN + payload.len());
    out.extend_from_slice(&(channel | KCP_CHANNEL_V2_FLAG).to_le_bytes());
    out.extend_from_slice(&request_id.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// KCP 通道消息的拆头错误。
#[derive(Debug, Error)]
pub(crate) enum KcpChannelMessageError {
    /// 消息短于通道头，拿不出通道号。
    #[error("kcp channel message too short: actual {actual} bytes")]
    TooShort {
        /// 实际字节数。
        actual: usize,
    },
    /// v2 通道头声明了 request_id，但后面剩余不足 4 字节。
    #[error("kcp v2 channel {channel} missing request id: actual {actual} bytes")]
    RequestIdTooShort {
        /// 剥掉标志后的通道号。
        channel: u32,
        /// 实际字节数（含通道头）。
        actual: usize,
    },
    /// 通道号不在已知集合里。
    #[error("unknown kcp channel {channel}")]
    UnknownChannel {
        /// 拆出来的通道号（已剥掉 v2 标志）。
        channel: u32,
    },
}

/// 通道号是否已接入。
///
/// 单独抽出来是为了让「先判通道、再读 request_id」的顺序只有一个实现：
/// 未知通道即使带 v2 标志也直接报 `UnknownChannel`，不必再纠结后面的
/// 字节够不够。
fn is_known_channel(channel: u32) -> bool {
    matches!(
        channel,
        KCP_CHAN_FS_DOWNLOAD
            | KCP_CHAN_TRANSFER
            | KCP_CHAN_MEMFILE
            | KCP_CHAN_SCREEN_INPUT
            | KCP_CHAN_RTT_PROBE
            | KCP_CHAN_CLIPBOARD
            | KCP_CHAN_CONTROL_WAKE
    )
}

/// 拆出通道号、request_id 与通道正文。
///
/// 只认四个已接入的通道：未登记通道返回错误而不是静默丢弃，让版本不一致在
/// 日志里立刻可见。v1 消息的 request_id 一律为 0。
pub(crate) fn split_kcp_channel_message(
    message: &[u8],
) -> Result<(u32, u32, &[u8]), KcpChannelMessageError> {
    let Some(head) = message.get(..KCP_CHANNEL_HEADER_LEN) else {
        return Err(KcpChannelMessageError::TooShort { actual: message.len() });
    };
    let word = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let is_v2 = word & KCP_CHANNEL_V2_FLAG != 0;
    let channel = if is_v2 { word & !KCP_CHANNEL_V2_FLAG } else { word };

    if !is_known_channel(channel) {
        return Err(KcpChannelMessageError::UnknownChannel { channel });
    }
    if !is_v2 {
        return Ok((channel, 0, &message[KCP_CHANNEL_HEADER_LEN..]));
    }

    let body_start = KCP_CHANNEL_HEADER_LEN + KCP_CHANNEL_REQUEST_ID_LEN;
    let Some(rid) = message.get(KCP_CHANNEL_HEADER_LEN..body_start) else {
        return Err(KcpChannelMessageError::RequestIdTooShort { channel, actual: message.len() });
    };
    let request_id = u32::from_le_bytes([rid[0], rid[1], rid[2], rid[3]]);
    Ok((channel, request_id, &message[body_start..]))
}

/// 把一条 KCP 完整消息转交给对应原生命令 handler。
///
/// `request_id` 来自 v2 通道头；v1 消息为 0（与升级前的行为一致）。原生
/// handler 只把它用于日志与事件附带字段，填 0 不影响落库结果。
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

    let (channel, request_id, payload) = match split_kcp_channel_message(message) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(%agent_id, bytes = message.len(), %error, "kcp lane message rejected");
            return;
        }
    };

    // KCP 通道只由 Rust agent 使用，字段一律小端；显式切回 Le，避免被外层
    // Archon 的 Be 作用域读反。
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
        KCP_CHAN_CONTROL_WAKE => {
            // 仅用于下行唤醒；上行收到同样消息直接忽略。
            return;
        }
        KCP_CHAN_RTT_PROBE => {
            // 上行若带 `[monitor_count, active_monitor]`（≥2 字节），刷新目标显示器拓扑供前端多屏切换。
            if payload.len() >= 2 {
                crate::frame_sink::FrameSink::global()
                    .set_monitor_info(agent_id, payload[0], payload[1]);
            }
            return;
        }
        KCP_CHAN_CLIPBOARD => {
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    handle_clipboard_callback(
                        &plane.registry,
                        &plane.database,
                        &plane.events,
                        agent_id,
                        request_id,
                        payload,
                    ),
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
            tracing::info!(%agent_id, channel, request_id, bytes = payload.len(), "kcp lane message dispatched");
        }
        Err(error) => {
            tracing::warn!(%agent_id, channel, request_id, %error, "kcp lane handler failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 拼一条 v1 消息：`[chan][payload]`。
    fn v1_message(channel: u32, payload: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(KCP_CHANNEL_HEADER_LEN + payload.len());
        message.extend_from_slice(&channel.to_le_bytes());
        message.extend_from_slice(payload);
        message
    }

    /// 拼一条 v2 消息：`[chan|FLAG][request_id][payload]`。
    fn v2_message(channel: u32, request_id: u32, payload: &[u8]) -> Vec<u8> {
        let word = channel | KCP_CHANNEL_V2_FLAG;
        let mut message =
            Vec::with_capacity(KCP_CHANNEL_HEADER_LEN + KCP_CHANNEL_REQUEST_ID_LEN + payload.len());
        message.extend_from_slice(&word.to_le_bytes());
        message.extend_from_slice(&request_id.to_le_bytes());
        message.extend_from_slice(payload);
        message
    }

    #[test]
    fn v1_message_yields_channel_and_zero_request_id() {
        let message = v1_message(KCP_CHAN_FS_DOWNLOAD, &[0xAA, 0xBB]);
        let (channel, request_id, payload) =
            split_kcp_channel_message(&message).expect("v1 应能拆开");
        assert_eq!(channel, KCP_CHAN_FS_DOWNLOAD);
        assert_eq!(request_id, 0, "v1 没有 request_id，必须补 0");
        assert_eq!(payload, &[0xAA, 0xBB]);
    }

    #[test]
    fn v2_message_yields_channel_and_request_id() {
        let message = v2_message(KCP_CHAN_TRANSFER, 42, &[1, 2, 3]);
        let (channel, request_id, payload) =
            split_kcp_channel_message(&message).expect("v2 应能拆开");
        assert_eq!(channel, KCP_CHAN_TRANSFER, "v2 标志位必须被剥掉");
        assert_eq!(request_id, 42);
        assert_eq!(payload, &[1, 2, 3]);
    }

    #[test]
    fn v2_header_without_request_id_is_rejected() {
        let word = KCP_CHAN_MEMFILE | KCP_CHANNEL_V2_FLAG;
        let message = word.to_le_bytes(); // 只有通道头，没有 4 字节 request_id
        match split_kcp_channel_message(&message) {
            Err(KcpChannelMessageError::RequestIdTooShort { channel, actual }) => {
                assert_eq!(channel, KCP_CHAN_MEMFILE);
                assert_eq!(actual, KCP_CHANNEL_HEADER_LEN);
            }
            other => panic!("应报 RequestIdTooShort，实际: {other:?}"),
        }
    }

    #[test]
    fn v2_request_id_partially_present_is_rejected() {
        let word = KCP_CHAN_SCREEN_INPUT | KCP_CHANNEL_V2_FLAG;
        let mut message = word.to_le_bytes().to_vec();
        message.extend_from_slice(&[0x01, 0x02]); // 只有 2 字节
        assert!(matches!(
            split_kcp_channel_message(&message),
            Err(KcpChannelMessageError::RequestIdTooShort { .. })
        ));
    }

    #[test]
    fn unknown_channel_is_rejected_in_both_versions() {
        assert!(matches!(
            split_kcp_channel_message(&v1_message(999, &[0])),
            Err(KcpChannelMessageError::UnknownChannel { channel: 999 })
        ));
        assert!(matches!(
            split_kcp_channel_message(&v2_message(999, 7, &[0])),
            Err(KcpChannelMessageError::UnknownChannel { channel: 999 })
        ));
    }

    #[test]
    fn short_message_below_header_is_rejected() {
        match split_kcp_channel_message(&[0x01, 0x02, 0x03]) {
            Err(KcpChannelMessageError::TooShort { actual }) => assert_eq!(actual, 3),
            other => panic!("应报 TooShort，实际: {other:?}"),
        }
    }
}
