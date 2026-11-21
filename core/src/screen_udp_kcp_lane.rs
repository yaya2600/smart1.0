//! 屏幕 UDP socket 的 KCP lane 分流（mux 接线）。
//!
//! 同一个 UDP socket 上跑两条 lane：屏幕帧（首字节 `0x00..=0x03` 的 18 字节明文头）
//! 与 KCP 可靠流（首字节 [`TRANSPORT_LANE_KCP`]）。本文件只做两件事：
//! 判断一个数据报是不是 KCP，以及把屏幕循环用的微秒换算成 KCP 需要的毫秒。
//! 会话状态、socket 收发都不在这里。
//!
//! 判别不能只看首字节：屏幕 lane 的关键帧请求（`IdrRequest`）首字节同样是
//! `0x02`，只看首字节会把屏幕控制包吞进 KCP 分支。因此这里要求「首字节是
//! KCP 标识」**且**「剩余字节能解出一个合法 KCP 段头」。合法屏幕包挡在
//! 这道门外的原因有两个：18 字节头减掉标识只剩 17 字节，不足 24 字节段头；
//! 即使凑够长度，段头命令字位置正好落在屏幕头的 `reserved` 低字节上
//! （发送端恒写 0），命令字不在 81..=84 里。
//!
//! 已知限制：KCP 段头只有 `conv`（由会话密钥派生），没有 `agent_id`，
//! 所以 KCP 包只能按源地址（peer）反查已经在屏幕 lane 注册过的条目。agent
//! 必须先发过一次屏幕 lane 包（保活即可），文件传输才有归宿。这是接入顺序
//! 问题，不是协议错误，记录在 PLAN 11.65 的「已知限制」里。

use red_cell_common::transport::kcp::{KCP_SEGMENT_HEADER_LEN, KCP_TICK_INTERVAL_MS, KcpSegment};
use red_cell_common::transport::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_TAG_LEN};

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
    let body = &datagram[TRANSPORT_LANE_TAG_LEN..];
    if body.len() < KCP_SEGMENT_HEADER_LEN {
        return None;
    }
    // 解码成功才算 KCP：屏幕 IdrRequest 也以 0x02 开头，但在上面两条判断
    // （长度不足 / 命令字为 0）处已被挡住，不会误吞屏幕控制包。
    KcpSegment::decode(body).ok()?;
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
    use red_cell_common::transport::kcp::KcpCommand;

    /// 段头里的连接号；测试只关心收发两侧一致，不关心它怎么派生。
    const CONV: u32 = 0x0A0B_0C0D;

    /// 组一个完整数据报：通道标识 + 段头 + 载荷。
    fn kcp_datagram(cmd: KcpCommand, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![TRANSPORT_LANE_KCP];
        let segment = KcpSegment { conv: CONV, cmd, frg: 0, wnd: 128, ts: 0, sn: 0, una: 0 };
        segment.encode(payload, &mut bytes).unwrap();
        bytes
    }

    /// 合法 KCP 段必须被认出来，且返回的是含通道标识的整包。
    #[test]
    fn push_segment_is_recognised_as_kcp() {
        let datagram = kcp_datagram(KcpCommand::Push, b"hello");
        let taken = try_take_kcp(&datagram).expect("合法 KCP 段必须命中");
        assert_eq!(taken, datagram.as_slice(), "必须返回整包，不能剥掉通道标识");
    }

    /// 屏幕 lane 的数据包首字节是 0，不能进 KCP 分支。
    #[test]
    fn screen_data_datagram_is_not_kcp() {
        let mut datagram = vec![0u8; 64];
        datagram[0] = 0;
        assert!(try_take_kcp(&datagram).is_none());
    }

    /// 屏幕 IdrRequest 同样是 0x02 开头，必须留在屏幕 lane。
    #[test]
    fn screen_idr_request_is_not_kcp() {
        let mut datagram = vec![0u8; 18];
        datagram[0] = 2;
        assert!(try_take_kcp(&datagram).is_none(), "18 字节 IdrRequest 不得被 KCP 吞掉");
    }

    /// 首字节对、但不够一个段头，按屏幕包处理。
    #[test]
    fn short_kcp_tagged_datagram_is_rejected() {
        let datagram = vec![TRANSPORT_LANE_KCP; 1 + KCP_SEGMENT_HEADER_LEN - 1];
        assert!(try_take_kcp(&datagram).is_none());
    }

    /// 首字节对、长度够，但命令字非法（这里是 0），仍按屏幕包处理。
    #[test]
    fn unknown_command_is_rejected() {
        let mut datagram = vec![0u8; 1 + KCP_SEGMENT_HEADER_LEN];
        datagram[0] = TRANSPORT_LANE_KCP;
        assert!(try_take_kcp(&datagram).is_none());
    }

    /// 声明的载荷长度超过实际字节数，解码失败，不算 KCP。
    #[test]
    fn truncated_payload_is_rejected() {
        let mut datagram = kcp_datagram(KcpCommand::Push, b"ok");
        // 段头从下标 1 开始；载荷长度字段在段头偏移 20，即整包 21..25。
        datagram[21..25].copy_from_slice(&200u32.to_le_bytes());
        assert!(try_take_kcp(&datagram).is_none());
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
