//! 单 UDP socket 上的通道复用（lane mux）。
//!
//! 屏幕帧与 KCP 可靠流共用同一个 UDP socket：每个数据报首字节是通道标识，
//! 接收端先读这一字节，再决定把剩余字节交给哪条 lane。这样文件传输不必
//! 另开端口，也避免 NAT 上多一条映射。
//!
//! 与 `screen` 模块同一口径：这里只放纯数据层（标识常量、字节编解码、
//! 状态机），不创建 socket、不持有运行时，agent 与 teamserver 两侧共用。

pub mod kcp;

/// 通道标识：屏幕帧，交给 `screen` 模块的 FEC / NACK lane。
pub const TRANSPORT_LANE_SCREEN: u8 = 0x01;

/// 通道标识：KCP 可靠流（文件 2530 / memfile 2560 / 控制 2600）。
///
/// 取 `0x04` 而不是旧值 `0x02`：`0x02` 与屏幕 `IdrRequest` 的首字节重叠，
/// 分流时只能靠试探解析段头区分；Native Wire v3 的 KCP 载荷已加密，无法
/// 再解析明文段头，因此改用屏幕类型（`0x00..=0x03`）之外的单字节标识。
pub const TRANSPORT_LANE_KCP: u8 = 0x04;

/// 每个数据报最前面的通道标识长度，单位字节。
///
/// 固定 1 字节而不是变长：接收端拿到的第一个字节就能决定分流，
/// 不需要先解析任何头，也不给伪造长度留空间。
pub const TRANSPORT_LANE_TAG_LEN: usize = 1;

/// 该标识是否是本实现认识的通道。
pub const fn is_known_lane(tag: u8) -> bool {
    matches!(tag, TRANSPORT_LANE_SCREEN | TRANSPORT_LANE_KCP)
}
