//! KCP 可靠传输的纯状态机实现。
//!
//! KCP 只解决「可靠 + 有序 + 重传」；握手沿用 ECDH / INIT 流程，线上载荷
//! 由 [`KcpSession`] 用会话密钥派生的 AES-256-GCM 密钥封装（Native Wire v3）。
//! 本模块先落地段头编解码与参数表，ARQ 引擎（发送 / 接收队列、超时重传、
//! 单拍推进）随后按子模块接入。
//!
//! 参数取 PLAN 11.55 的起步值：tick 10 ms，窗口 128。KCP 自身不控带宽，
//! 丢包时会持续重传，因此调用方必须每 tick 设发送上限，否则会把同一
//! socket 上的屏幕流挤掉。

pub mod arq;
// 发送侧收尾（ACK / 重传 / 每 tick 发送）单独成文件，避免 arq.rs 越过 300 行。
mod arq_flush;
// 接收侧（乱序缓存 / 消息重组 / 窗口通告）同样拆文件，避免单文件越过 300 行。
mod arq_recv;
// 窗口通告与窗口探测单独成文件：两个窗口方向相反，混在一处最容易写反。
mod arq_window;
// 会话装配层：把发送侧与接收侧拼成能直接读写 UDP 数据报的门面。
pub mod segment;
// KCP 数据报的 AES-256-GCM 封装（Native Wire v3）。
mod secure;
mod session;

pub use arq::{
    KCP_DEAD_LINK_MULT, KCP_FAST_RESEND_SKIP, KCP_RTO_DEF_MS, KCP_RTO_MAX_MS, KCP_RTO_MIN_MS,
    KcpRto, KcpSendEntry, KcpSendState, KcpSender,
};
pub use arq_flush::{KCP_MAX_SEGMENTS_PER_TICK, KCP_RTO_BACKOFF_MULT, KcpOutbound};
pub use arq_recv::{KcpRecvBuffer, KcpRecvEntry, KcpRecvOutcome};
pub use arq_window::KCP_WND_PROBE_INTERVAL_MS;
pub(crate) use secure::KcpCrypto;
pub use secure::parse_kcp_agent_id;
pub use segment::{KCP_SEGMENT_HEADER_LEN, KcpCommand, KcpSegment, KcpSegmentError};
pub use session::KcpSession;

#[cfg(test)]
mod arq_flush_tests;
#[cfg(test)]
mod arq_recv_tests;
#[cfg(test)]
mod arq_tests;
#[cfg(test)]
mod arq_window_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;

/// 单个 KCP 数据报的 MTU 上限，单位字节。
///
/// 取值 1200：与屏幕 lane 的载荷上限一致，复用同一 socket 时两者都躲开
/// PPPoE（1492）与隧道封装的路径 MTU 陷阱。这个 MTU 含通道标识与段头。
pub const KCP_MTU_BYTES: usize = 1200;

/// KCP lane 外层的明文 `agent_id` 长度，单位字节（小端 u32）。
pub const KCP_AGENT_ID_LEN: usize = 4;

/// AES-256-GCM nonce 长度，单位字节。
pub const KCP_NONCE_LEN: usize = 12;

/// AES-256-GCM 认证标签长度，单位字节。
pub const KCP_AUTH_TAG_LEN: usize = 16;

/// 单条 KCP 数据报的加密封装开销（agent_id + nonce + tag），单位字节。
pub const KCP_CRYPTO_OVERHEAD: usize = KCP_AGENT_ID_LEN + KCP_NONCE_LEN + KCP_AUTH_TAG_LEN;

/// 单段能携带的最大用户数据，单位字节。
///
/// 由 MTU 减掉通道标识、段头与 AEAD 封装开销得到：
/// 1200 - 1 - 24 - 4 - 12 - 16 = 1143。加密后整条数据报仍不超过 [`KCP_MTU_BYTES`]。
pub const KCP_MSS_BYTES: usize =
    KCP_MTU_BYTES - super::TRANSPORT_LANE_TAG_LEN - KCP_SEGMENT_HEADER_LEN - KCP_CRYPTO_OVERHEAD;

/// 默认发送窗口，单位段。
pub const KCP_SND_WND: u16 = 128;

/// 默认接收窗口，单位段。
pub const KCP_RCV_WND: u16 = 128;

/// 状态机推进间隔，单位毫秒。
///
/// 10 ms 是 PLAN 11.55 的起步值：比 KCP 参考实现的 100 ms 激进，换来
/// 屏幕上更低的控制延迟；文件传输靠窗口与每 tick 上限控流量。
pub const KCP_TICK_INTERVAL_MS: u32 = 10;

/// nodelay 起步值：1 = 关闭延迟 ACK 的等待，收到数据立即回 ACK。
pub const KCP_DEFAULT_NODELAY: u8 = 1;

/// interval 起步值：内部 flush 的最小间隔，单位毫秒。
pub const KCP_DEFAULT_INTERVAL_MS: u32 = 10;

/// resend 起步值：快速重传阈值（跳过多少个包就重传），0 表示关闭。
pub const KCP_DEFAULT_RESEND: u32 = 2;

/// nc 起步值：1 = 关闭拥塞窗口，改用固定窗口加每 tick 上限控带宽。
pub const KCP_DEFAULT_NC: u8 = 1;

/// conv 被哈希成 0 时的替身值。
///
/// conv = 0 在日志与抓包里和「未初始化」无法区分，统一映射成 1。
pub const KCP_CONV_FALLBACK: u32 = 1;

/// 由会话标识派生 KCP 连接号 conv。
///
/// 收发两侧必须算出同一个值，否则对端会把包当成别的连接丢掉。这里用
/// 域分隔的 SHA-256 取前 4 字节小端：会话标识变化即换连接号，避免上一轮
/// 会话的重传包串进新会话。空标识也返回确定值。
pub fn derive_conv(session_id: &[u8]) -> u32 {
    /// 域分隔前缀：防止同一份会话标识在别的哈希用途里撞出相同结果。
    const DOMAIN: &[u8] = b"smartlink-kcp-conv-v1";

    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    hasher.update(session_id);
    let digest = hasher.finalize();

    let mut first_four = [0u8; 4];
    first_four.copy_from_slice(&digest[..4]);
    let conv = u32::from_le_bytes(first_four);
    if conv == 0 { KCP_CONV_FALLBACK } else { conv }
}
