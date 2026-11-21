//! 屏幕 UDP socket 的 KCP lane 分流（Specter 侧接线）。
//!
//! 同一个 UDP socket 上跑两条 lane：屏幕帧（首字节 `0x00..=0x03` 的 18 字节
//! 明文头）与 KCP 可靠流（首字节 [`TRANSPORT_LANE_KCP`]）。本文件只做三件事：
//! 判断一个数据报是不是 KCP、把微秒换算成 KCP 需要的毫秒、给 KCP 提供一条
//! 进程级单调时间轴。会话状态、socket 收发都不在这里。
//!
//! 判别不能只看首字节：屏幕 lane 的关键帧请求（`IdrRequest`）首字节同样是
//! `0x02`，只看首字节会把屏幕控制包吞进 KCP 分支。因此这里要求「首字节是
//! KCP 标识」**且**「剩余字节能解出一个合法 KCP 段头」。合法屏幕包挡在
//! 这道门外的原因有两个：18 字节头减掉标识只剩 17 字节，不足 24 字节段头；
//! 即使凑够长度，段头命令字位置正好落在屏幕头的 `reserved` 低字节上
//! （发送端恒写 0），命令字不在 81..=84 里。
//!
//! 与 core 侧 `screen_udp_kcp_lane.rs` 的差别只有一处：[`elapsed_ms`]。
//! core 的屏幕循环自带 `ScreenClock`，KCP 时间可以从它换算；agent 侧还有
//! BOF 线程要发 KCP 包，必须在没有 `ScreenClock` 的线程上也拿到同一根时间轴。
//! 两处各用一套起点时，KCP 会看到时间倒退（`saturating_sub` 恒 0 → 永不
//! 重传，或者成批假超时），所以屏幕循环与 BOF 桥接都必须调 [`elapsed_ms`]。
//!
//! 已知限制：KCP 段头只有 `conv`（由会话密钥派生），没有 `agent_id`，
//! 所以 KCP 包只能从屏幕 lane 已建立的那条 peer 上收发。agent 必须先发过
//! 一次屏幕 lane 包（保活即可），文件传输才有归宿。这是接入顺序问题，
//! 不是协议错误，记录在 PLAN 的「已知限制」里。

use red_cell_common::transport::kcp::{KCP_SEGMENT_HEADER_LEN, KcpSegment};
use red_cell_common::transport::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_TAG_LEN};

/// 进程级 KCP 时间轴原点。
///
/// 用 `OnceLock` 而不是静态可变变量：第一次调用时定住原点，之后所有线程
/// （屏幕循环、每个 BOF 线程）读到的都是同一个 `Instant`，无需加锁。
static KCP_CLOCK_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// 判断数据报是否属于 KCP lane；是则返回整包（含首字节）。
///
/// 返回整包而不是剥掉首字节的切片：调用方要原样交给
/// `KcpSession::on_datagram`，而它自己会校验并跳过通道标识；这里再切一刀
/// 只会让两处对「标识在哪」多一份约定。
pub(crate) fn try_take_kcp(datagram: &[u8]) -> Option<&[u8]> {
    if datagram.first().copied() != Some(TRANSPORT_LANE_KCP) {
        return None;
    }
    if datagram.len() < TRANSPORT_LANE_TAG_LEN {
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

/// 进程启动至今的毫秒数（KCP 时间轴）。
///
/// 屏幕循环与 BOF 线程必须共用这一个函数：各自的 `Instant` 起点不同，
/// 混用会让同一会话内的 `now_ms` 忽大忽小，KCP 的时间比较随之失真。
pub(crate) fn elapsed_ms() -> u32 {
    let start = KCP_CLOCK_START.get_or_init(std::time::Instant::now);
    let micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    now_ms(micros)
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

    /// 进程级时间轴必须单调不减：连续两次取值不能倒退。
    #[test]
    fn elapsed_milliseconds_are_monotonic() {
        let first = elapsed_ms();
        let second = elapsed_ms();
        assert!(second >= first, "进程级 KCP 时间轴不得倒退");
    }
}
