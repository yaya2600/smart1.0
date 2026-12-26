//! 屏幕 UDP socket 的 KCP lane 分流（mux 接线）。
//!
//! 同一个 UDP socket 上跑两条 lane：屏幕帧（首字节 `0x00..=0x03` 的 18 字节明文头）
//! 与 KCP 可靠流（首字节 [`TRANSPORT_LANE_KCP`]）。本文件只做两件事：
//! 判断一个数据报是不是 KCP，以及把屏幕循环用的微秒换算成 KCP 需要的毫秒。
//! 会话状态、socket 收发都不在这里。
//!
//! Native Wire v3 的 KCP 载荷已整体加密，分流只按单字节通道标识判断；
//! 该标识取 `0x04`，与屏幕数据报类型（`0x00..=0x03`）互不重叠。段头是否
//! 合法、认证是否通过交给 `KcpSession::on_datagram` 处理。
//!
//! 已知限制：KCP 段头只有 `conv`（由会话密钥派生），没有 `agent_id`，
//! 所以 KCP 包只能按源地址（peer）反查已经在屏幕 lane 注册过的条目。agent
//! 必须先发过一次屏幕 lane 包（保活即可），文件传输才有归宿。这是接入顺序
//! 问题，不是协议错误，记录在 PLAN 11.65 的「已知限制」里。

use red_cell_common::transport::TRANSPORT_LANE_KCP;
use red_cell_common::transport::kcp::KCP_TICK_INTERVAL_MS;

/// KCP 状态机推进间隔，单位微秒。
///
/// 由 [`KCP_TICK_INTERVAL_MS`]（10 ms，出处 PLAN 11.55）换算而来：屏幕 UDP
/// 循环的睡眠时长以微秒为单位，这里必须统一到微秒再参与 `min`，否则两套
/// 单位混用会把 10 毫秒变成 10 微秒，每拍都推 KCP 并把 socket 打满。
pub(crate) const KCP_LANE_TICK_US: u64 = KCP_TICK_INTERVAL_MS as u64 * 1000;

/// 判断数据报是否属于 KCP lane；是则返回整包（含首字节）。
///
/// 返回整包而不是剥掉首字节的切片：调用方要原样交给
/// `KcpSession::on_datagram`，而它自己会校验并跳过通道标识；这里再切一刀
/// 只会让两处对「标识在哪」多一份约定。
pub(crate) fn try_take_kcp(datagram: &[u8]) -> Option<&[u8]> {
    if datagram.first().copied() != Some(TRANSPORT_LANE_KCP) {
        return None;
    }
    Some(datagram)
}

/// 把单调微秒时刻换算成 KCP 需要的毫秒。
///
/// KCP 的 `ts` / `now_ms` 都是毫秒（见段头文档），屏幕循环用微秒。超出
/// `u32` 的部分饱和而不是回绕：回绕会让时间倒退，触发成批假超时重传。
pub(crate) fn now_ms(now_us: u64) -> u32 {
    (now_us / 1000).min(u64::from(u32::MAX)) as u32
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use red_cell_common::transport::TRANSPORT_LANE_KCP;

    /// 带 KCP 通道标识的数据报必须命中并原样返回。
    #[test]
    fn kcp_tagged_datagram_is_recognised() {
        let datagram = vec![TRANSPORT_LANE_KCP; 64];
        let taken = try_take_kcp(&datagram).expect("带 KCP 标识的数据报必须命中");
        assert_eq!(taken, datagram.as_slice(), "必须返回整包，不能剥掉通道标识");
    }

    /// 四种屏幕数据报类型都不能被 KCP 分流吞掉。
    #[test]
    fn screen_datagram_types_are_not_kcp() {
        for screen_type in 0u8..=3 {
            let mut datagram = vec![0u8; 64];
            datagram[0] = screen_type;
            assert!(try_take_kcp(&datagram).is_none(), "屏幕类型 {screen_type} 不得被 KCP 吞掉");
        }
    }

    /// 微秒转毫秒：截断小数部分，超上限饱和。
    #[test]
    fn milliseconds_are_truncated_and_saturated() {
        assert_eq!(now_ms(0), 0);
        assert_eq!(now_ms(999), 0);
        assert_eq!(now_ms(1_999), 1);
        assert_eq!(now_ms(u64::MAX), u32::MAX);
    }
}
