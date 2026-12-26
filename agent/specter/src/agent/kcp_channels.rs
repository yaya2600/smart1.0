//! Specter 侧 KCP 通道号。
//!
//! 这些数字是线格式的一部分：core 收到 KCP 消息后按前 4 字节通道号分派，
//! 两侧不一致就是协议漂移。唯一权威定义在 `core/src/screen_udp_kcp_dispatch.rs`，
//! 本文件只做镜像，改任何一条都必须同步改 core 并跑 `kcp` 单测。

/// 文件系统下载分片通道。
///
/// core 侧把它交给 `handle_filesystem_callback`，按 `[2 u32][mode u32]...`
/// 的下载子协议解析。Specter 的 `download.rs` 走的就是这条通道。
pub(crate) const KCP_CHAN_FS_DOWNLOAD: u32 = 2515;

/// BOF 文件传输通道（core 侧 `KCP_CHAN_TRANSFER`）。
///
/// 目前 Specter 未接入；保留常量是为了让「四条通道」在同一处可见，
/// 接线时不必再去 core 翻数字。
#[allow(dead_code)]
pub(crate) const KCP_CHAN_TRANSFER: u32 = 2530;

/// 内存文件通道（core 侧 `KCP_CHAN_MEMFILE`）。
///
/// 目前 Specter 未接入，保留原因同 [`KCP_CHAN_TRANSFER`]。
#[allow(dead_code)]
pub(crate) const KCP_CHAN_MEMFILE: u32 = 2560;

/// 屏幕输入（鼠标 / 键盘）通道（core 侧 `KCP_CHAN_SCREEN_INPUT`）。
pub(crate) const KCP_CHAN_SCREEN_INPUT: u32 = 2600;

/// 静默 RTT 探针通道（core 侧 `KCP_CHAN_RTT_PROBE`），仅用于维持 KCP 往返时延采样。
pub(crate) const KCP_CHAN_RTT_PROBE: u32 = 2605;

/// 控制唤醒通道（core 侧 `KCP_CHAN_CONTROL_WAKE`）：收到后立刻结束睡眠拉取 HTTP 任务。
pub(crate) const KCP_CHAN_CONTROL_WAKE: u32 = 2606;

/// 剪切板请求/回执通道（core 侧 `KCP_CHAN_CLIPBOARD`）。
pub(crate) const KCP_CHAN_CLIPBOARD: u32 = 2610;

/// 通道头 v2 标志（core 侧 `KCP_CHANNEL_V2_FLAG`）。
///
/// 通道号最高位置 1，表示后面紧跟 4 字节小端 request_id。通道号实际只有
/// 2515 / 2530 / 2560 / 2600，最高位永远是 0，所以不会和真实通道号冲突。
/// 改这里等于改线格式。
pub(crate) const KCP_CHANNEL_V2_FLAG: u32 = 0x8000_0000;
