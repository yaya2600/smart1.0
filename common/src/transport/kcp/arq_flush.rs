//! KCP ARQ 发送侧第二刀：ACK 处理、快速重传、超时扫描与每 tick 发送。
//!
//! [`KcpSender`] 的切段入队与 RTO 估计在 `arq.rs`；本文件用独立的 `impl` 块
//! 补齐发送侧收尾：对端确认到达时推进 `snd_una` 并采样 RTT，重复确认累计到
//! 阈值触发快速重传，每个 tick 把判丢、超时、待发的段整理成待发送列表。
//!
//! 这里不碰 socket、不读系统时钟：时间戳全部由调用方传入，单测可以整段快进。

use super::arq::{KCP_FAST_RESEND_SKIP, KCP_RTO_MAX_MS, KcpSendEntry, KcpSendState, KcpSender};
use super::segment::{KcpCommand, KcpSegment};

/// 每个 tick 最多产出的待发段数，单位段。
///
/// 取 64：KCP lane 与屏幕流共用同一个 UDP socket，一次 flush 把 128 段全塞
/// 进去会挤掉屏幕帧。丢包场景下新段与重传合起来也不超过这个上限，剩余部分
/// 留到下一个 10 ms tick，相当于给 KCP 加了一道发送侧限速。
pub const KCP_MAX_SEGMENTS_PER_TICK: usize = 64;

/// 超时重传时 RTO 的退避倍数。
///
/// 取 2：与 TCP / KCP 一致。连续丢包时迅速放宽重传间隔，避免在拥塞链路上
/// 把同一段反复打爆，同时把每 tick 的发送预算留给还没发过的段。
pub const KCP_RTO_BACKOFF_MULT: u32 = 2;

/// RTT 采样的下限保护，单位毫秒。
///
/// 取 1：同一 tick 内发出并确认时差为 0，直接喂给 [`super::KcpRto`] 会把
/// `srtt` 压到 0，使 RTO 退化到下限。按 1 ms 采一个最小样本。
const KCP_RTT_SAMPLE_FLOOR_MS: u32 = 1;

/// 一段待发送数据：段头加载荷。
///
/// 载荷必须跟着段头一起返回：调用方要用它调 [`KcpSegment::encode`]，而
/// 借用 [`KcpSender::buf`] 期间无法把其中的 `Vec<u8>` 再借出来，因此出队时
/// 克隆。单段上限 [`super::KCP_MSS_BYTES`]，克隆开销可以忽略。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KcpOutbound {
    /// 段头。`wnd` 填本端当前接收窗口剩余容量，供对端做发送闸门。
    pub segment: KcpSegment,
    /// 段载荷，长度不超过 [`super::KCP_MSS_BYTES`]。
    pub payload: Vec<u8>,
}

impl KcpSender {
    /// 处理一个对端确认，`ack_sn` 为对端已连续收到的最大序号。
    ///
    /// 采用累计确认语义：`sn <= ack_sn` 的段全部标记已确认，`sn > ack_sn`
    /// 的在途段各累加一次「被跳过」计数，达到 [`KCP_FAST_RESEND_SKIP`] 就
    /// 判丢，交给下一次 [`KcpSender::update`] 立即重发。
    ///
    /// 陈旧 ACK 直接丢弃：重复计数会把正常段误判成丢包。越界 ACK（超过已
    /// 分配的最大序号）按最大序号截断，避免 `snd_una` 越过 `next_sn`。
    pub fn input_ack(&mut self, ack_sn: u32, now_ms: u32) {
        if self.next_sn == 0 || ack_sn < self.snd_una {
            return;
        }
        let ack_sn = ack_sn.min(self.next_sn.saturating_sub(1));

        for index in 0..self.buf.len() {
            let entry = &mut self.buf[index];
            if entry.sn <= ack_sn {
                if entry.state != KcpSendState::Acked {
                    entry.state = KcpSendState::Acked;
                    // 只在首次发送的样本上做 RTT 估计：重传过的段分不清是哪
                    // 一次到达，采样会把往返时延算成重传间隔（Karn 规则）。
                    if entry.xmit == 1 {
                        let rtt = now_ms.saturating_sub(entry.ts).max(KCP_RTT_SAMPLE_FLOOR_MS);
                        self.rto.update(rtt);
                    }
                }
            } else if entry.state == KcpSendState::Sent {
                entry.fast_ack = entry.fast_ack.saturating_add(1);
                if entry.fast_ack >= KCP_FAST_RESEND_SKIP {
                    entry.state = KcpSendState::Lost;
                    entry.resend_ts = now_ms;
                }
            }
        }

        self.snd_una = ack_sn.saturating_add(1);
        // 只回收队头连续的已确认段；乱序确认留下的空洞必须留在队列里，
        // 否则重传列表会和序号窗口脱节，`snd_una` 也会跳进未发送区间。
        while self.buf.front().is_some_and(|entry| entry.state == KcpSendState::Acked) {
            self.buf.pop_front();
        }
    }

    /// 推进一个 tick，返回本 tick 允许发出的段。
    ///
    /// 优先级从高到低：判丢段（快速重传）→ 超时段 → 首次发送的新段。先补
    /// 空洞再发新段，接收端的乱序缓存才不会一直被占着。单 tick 输出不超过
    /// [`KCP_MAX_SEGMENTS_PER_TICK`]，被截断的段保持原状态留到下一个 tick。
    pub fn update(&mut self, now_ms: u32) -> Vec<KcpOutbound> {
        let mut out: Vec<KcpOutbound> = Vec::new();
        if self.buf.is_empty() {
            return out;
        }
        let conv = self.conv;
        let una = self.snd_una;
        let base_rto = self.rto.rto;
        let window_end = una.saturating_add(u32::from(self.effective_window()));
        let local_wnd = self.local_rcv_wnd;

        // 一、快速重传：跳过计数已到阈值的段立刻补发。
        for index in 0..self.buf.len() {
            if out.len() >= KCP_MAX_SEGMENTS_PER_TICK {
                break;
            }
            let entry = &mut self.buf[index];
            if entry.state != KcpSendState::Lost {
                continue;
            }
            entry.state = KcpSendState::Sent;
            entry.xmit = entry.xmit.saturating_add(1);
            entry.ts = now_ms;
            entry.resend_ts = now_ms.saturating_add(entry.rto);
            out.push(build_outbound(entry, conv, una, local_wnd, now_ms));
        }

        // 二、超时重传：到点仍未确认的段按退避倍数放宽下一次超时。
        for index in 0..self.buf.len() {
            if out.len() >= KCP_MAX_SEGMENTS_PER_TICK {
                break;
            }
            let entry = &mut self.buf[index];
            if entry.state != KcpSendState::Sent || now_ms < entry.resend_ts {
                continue;
            }
            entry.xmit = entry.xmit.saturating_add(1);
            entry.rto = entry.rto.saturating_mul(KCP_RTO_BACKOFF_MULT).min(KCP_RTO_MAX_MS);
            entry.ts = now_ms;
            entry.resend_ts = now_ms.saturating_add(entry.rto);
            out.push(build_outbound(entry, conv, una, local_wnd, now_ms));
        }

        // 三、首次发送：只发窗口内的段。窗口外的段等 ACK 把 `snd_una` 推
        // 上来再发，避免无上限地把重传包堆进同一个 socket。
        for index in 0..self.buf.len() {
            if out.len() >= KCP_MAX_SEGMENTS_PER_TICK {
                break;
            }
            let entry = &mut self.buf[index];
            if entry.state != KcpSendState::Queued || entry.sn >= window_end {
                continue;
            }
            entry.state = KcpSendState::Sent;
            entry.xmit = 1;
            // 首次发送不继承旧退避：入队时复制的是当时的估计值，队列里等
            // 久了那个值可能已经过期。
            entry.rto = base_rto;
            entry.ts = now_ms;
            entry.resend_ts = now_ms.saturating_add(entry.rto);
            self.snd_nxt = self.snd_nxt.max(entry.sn.saturating_add(1));
            out.push(build_outbound(entry, conv, una, local_wnd, now_ms));
        }

        // 四、窗口探测：对端窗口为 0 且还有数据发不出去时，按间隔要一次通告。
        if out.is_empty()
            && let Some(probe) = self.window_probe(now_ms)
        {
            out.push(probe);
        }

        out
    }

    /// 队头段是否已超过死链阈值：从最近一次发送算起超过 `rto * 20`。
    ///
    /// 只看队头：后面的段即使等得久，也更可能是队头丢包造成的连带等待，
    /// 由调用方按整条连接处理，避免逐段判断互相打架。
    pub fn is_dead_link(&self, now_ms: u32) -> bool {
        match self.buf.front() {
            Some(entry) if entry.xmit > 0 => {
                now_ms.saturating_sub(entry.ts) > self.rto.dead_link_ms()
            }
            _ => false,
        }
    }
}

/// 按段表里的当前状态拼一个待发送项。
fn build_outbound(
    entry: &KcpSendEntry,
    conv: u32,
    una: u32,
    local_wnd: u16,
    ts: u32,
) -> KcpOutbound {
    KcpOutbound {
        segment: KcpSegment {
            conv,
            cmd: KcpCommand::Push,
            frg: entry.frg,
            wnd: local_wnd,
            ts,
            sn: entry.sn,
            una,
        },
        payload: entry.payload.clone(),
    }
}
