//! KCP ARQ 发送侧第四刀：对端窗口通告、窗口探测与段头窗口回填。
//!
//! 两个窗口必须分开看，混用会死锁：
//! - `peer_wnd`：对端在段头 `wnd` 字段里通告的接收容量，决定「我还能在途多少段」；
//! - `local_rcv_wnd`：本端接收缓存的剩余容量，决定「我发出的每个段头写多少」。
//!
//! 如果把对端窗口直接写进自己发出的段头，链路一忙双方就会互相把窗口压到 0，
//! 谁也不敢再发数据。因此这里只维护这两个字段，以及由它们派生的发送闸门。

use super::KCP_RCV_WND;
use super::arq::KcpSender;
use super::arq_flush::KcpOutbound;
use super::segment::{KcpCommand, KcpSegment};

/// 对端窗口为 0 时发窗口探测的最小间隔，单位毫秒。
///
/// 取 200 ms：探测包本身占发送预算，间隔太短会在窗口长时间为 0 时刷包；
/// 太长又会让对端回收窗口后多等一拍。10 ms tick 下相当于最多每 20 拍一发。
pub const KCP_WND_PROBE_INTERVAL_MS: u32 = 200;

impl KcpSender {
    /// 记录对端通告的接收窗口，单位段。
    ///
    /// 对端可能通告比本端 `window` 更大的值：本端仍然只按自己的窗口限制
    /// 在途量，取小在 [`KcpSender::effective_window`] 里完成，这里不截断，
    /// 保留原值便于日志复盘对端真实容量。
    pub fn apply_peer_wnd(&mut self, wnd: u16) {
        self.peer_wnd = wnd;
    }

    /// 记录本端接收缓存的剩余容量，单位段；发出的每个段头都用它回填 `wnd`。
    ///
    /// 调用方每 tick 从接收缓冲取一次 [`super::KcpRecvBuffer::recv_wnd`]，
    /// 保证对端看到的窗口和本端真实缓存同步；不更新就会一直通告初值，
    /// 对端把数据打进来才发现没地方放。
    pub fn set_local_rcv_wnd(&mut self, wnd: u16) {
        self.local_rcv_wnd = wnd;
    }

    /// 实际生效的发送窗口：本端窗口与对端通告取小，单位段。
    pub fn effective_window(&self) -> u16 {
        self.window.min(self.peer_wnd)
    }

    /// 吃一个到达段的窗口通告。
    ///
    /// KCP 的每个段头都带 `wnd`，所以不定向的 Push / ACK 都能顺手刷新；
    /// `WindowAsk` 是对方发来的探测，它的 `wnd` 也是有效通告，一并采纳。
    pub fn observe_peer_segment(&mut self, segment: &KcpSegment) {
        self.apply_peer_wnd(segment.wnd);
    }

    /// 处理带窗口通告的确认段：先刷新对端窗口，再走累计确认。
    pub fn input_ack_wnd(&mut self, ack_sn: u32, peer_wnd: u16, now_ms: u32) {
        self.apply_peer_wnd(peer_wnd);
        self.input_ack(ack_sn, now_ms);
    }

    /// 对端窗口为 0 且还有数据等着发时，按间隔产出一个窗口探测段。
    ///
    /// 返回 `None` 表示不需要探测：对端窗口非 0、队列为空，或距上次探测
    /// 不足 [`KCP_WND_PROBE_INTERVAL_MS`]。探测段的 `sn` / `una` 都取
    /// `snd_una`：它不参与序号推进，对端只读 `cmd` 和 `wnd`。
    pub fn window_probe(&mut self, now_ms: u32) -> Option<KcpOutbound> {
        if self.peer_wnd != 0 || self.buf.is_empty() {
            return None;
        }
        if let Some(last) = self.last_wnd_probe_ms
            && now_ms.saturating_sub(last) < KCP_WND_PROBE_INTERVAL_MS
        {
            return None;
        }
        self.last_wnd_probe_ms = Some(now_ms);
        Some(KcpOutbound {
            segment: KcpSegment {
                conv: self.conv,
                cmd: KcpCommand::WindowAsk,
                frg: 0,
                wnd: self.local_rcv_wnd,
                ts: now_ms,
                sn: self.snd_una,
                una: self.snd_una,
            },
            payload: Vec::new(),
        })
    }

    /// 新建发送侧时的默认本端接收窗口。
    pub(crate) const fn default_local_rcv_wnd() -> u16 {
        KCP_RCV_WND
    }
}
