//! KCP ARQ 发送侧状态机（第一刀：切段入队 + RTO 估计）。
//!
//! 本文件只负责两件事：把用户字节按 MSS 切片编号入队，以及按 RTT 样本
//! 维护重传超时。ACK 处理、快速重传、超时扫描和每 tick 发送上限会在后续
//! 轮次接进 `KcpSender`；接收方向（乱序缓存、窗口通告）放在最后一批。
//!
//! 时间一律由调用方传入毫秒，本模块不读系统时钟，单测可以直接喂时间戳。

use std::collections::VecDeque;

use super::{KCP_DEFAULT_RESEND, KCP_MSS_BYTES, KCP_RCV_WND, KCP_SND_WND};

/// 重传超时下限，单位毫秒。
///
/// 取 30 ms：低于这个值时，10 ms 的 tick 抖动会让同一段被连续重传。
pub const KCP_RTO_MIN_MS: u32 = 30;

/// 重传超时初值，单位毫秒。
///
/// 取 200 ms：尚无 RTT 样本时的保守值，与 KCP 参考实现的初始 RTO 同量级。
pub const KCP_RTO_DEF_MS: u32 = 200;

/// 重传超时上限，单位毫秒。
///
/// 取 60 s：再长就等于放弃这条连接，应由调用方按死链处理。
pub const KCP_RTO_MAX_MS: u32 = 60_000;

/// 快速重传阈值：同一段被跳过多少次未确认就立刻重传，单位次。
///
/// 直接复用 KCP 的 resend 起步值（2），保证与 [`KCP_DEFAULT_RESEND`] 同源。
pub const KCP_FAST_RESEND_SKIP: u32 = KCP_DEFAULT_RESEND;

/// 死链判定倍数：重传累计时长超过 `rto * 本值` 视为链路已死。
///
/// 取 20：与 KCP 参考实现的 `IKCP_DEADLINK` 取值一致。
pub const KCP_DEAD_LINK_MULT: u32 = 20;

/// 发送队列中一段的生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KcpSendState {
    /// 已编号入队但还没发出，等窗口或下一次 flush。
    Queued,
    /// 已发出，等待对端确认。
    Sent,
    /// 已收到对端确认，可以出队回收。
    Acked,
    /// 已判定丢失（快速重传或超时触发），等待重发。
    Lost,
}

/// 发送队列中的一段。
pub struct KcpSendEntry {
    /// 段序号，入队时分配，重传期间保持不变。
    pub sn: u32,
    /// 分片号，从本次写入的总片数减一递减到 0；0 表示最后一片。
    pub frg: u8,
    /// 最近一次发送时刻，单位毫秒。
    pub ts: u32,
    /// 本段当前使用的重传超时，单位毫秒。
    pub rto: u32,
    /// 已发送次数（含首次），用于死链判定。
    pub xmit: u32,
    /// 累计收到的重复 ACK 次数，达到 [`KCP_FAST_RESEND_SKIP`] 触发快速重传。
    pub fast_ack: u32,
    /// 段载荷，长度不超过 [`KCP_MSS_BYTES`]。
    pub payload: Vec<u8>,
    /// 当前状态。
    pub state: KcpSendState,
    /// 下一次允许重传的时刻，单位毫秒。
    pub resend_ts: u32,
}

/// RTT 平滑估计与当前重传超时。
///
/// 算法沿用 Jacobson/KCP：`srtt` 平滑 RTT，`rttvar` 平滑偏差，
/// `rto = srtt + 4 * rttvar`，最后夹在 [`KCP_RTO_MIN_MS`] 与
/// [`KCP_RTO_MAX_MS`] 之间。整数运算，不引入浮点。
#[derive(Debug, Clone, Copy)]
pub struct KcpRto {
    /// 平滑往返时延，单位毫秒；0 表示还没采到样本。
    pub srtt: u32,
    /// 往返时延偏差，单位毫秒。
    pub rttvar: u32,
    /// 当前重传超时，单位毫秒。
    pub rto: u32,
}

impl KcpRto {
    /// 默认值：没有 RTT 样本，超时取 [`KCP_RTO_DEF_MS`]。
    pub const fn new() -> Self {
        Self { srtt: 0, rttvar: 0, rto: KCP_RTO_DEF_MS }
    }

    /// 吃一个 RTT 样本并更新超时。
    ///
    /// 首样本直接定基线（`srtt = rtt`、`rttvar = rtt / 2`）；之后按 KCP 的
    /// 整数写法 `rttvar += (rtt - rttvar) / 4`、`srtt += (rtt - srtt) / 8`。
    /// 差值先转 i64 再除，避免「样本比估计小」时无符号回绕。
    pub fn update(&mut self, rtt_ms: u32) {
        if self.srtt == 0 {
            self.srtt = rtt_ms;
            self.rttvar = rtt_ms / 2;
        } else {
            let diff = i64::from(rtt_ms) - i64::from(self.srtt);
            self.rttvar = clamp_to_u32(i64::from(self.rttvar) + diff / 4);
            self.srtt = clamp_to_u32(i64::from(self.srtt) + diff / 8);
        }
        let candidate = self.srtt.saturating_add(self.rttvar.saturating_mul(4));
        self.rto = candidate.clamp(KCP_RTO_MIN_MS, KCP_RTO_MAX_MS);
    }

    /// 死链阈值：重传累计时长超过它就该判定链路已死，单位毫秒。
    pub fn dead_link_ms(&self) -> u32 {
        self.rto.saturating_mul(KCP_DEAD_LINK_MULT)
    }
}

impl Default for KcpRto {
    fn default() -> Self {
        Self::new()
    }
}

/// 把 i64 夹回 u32，负数按 0 处理。
fn clamp_to_u32(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// 发送侧 ARQ 状态：窗口、序号边界、待确认队列、RTO 估计。
pub struct KcpSender {
    /// 连接号，由 [`super::derive_conv`] 派生，收发两侧必须一致。
    pub conv: u32,
    /// 下一个待分配的段序号。
    pub next_sn: u32,
    /// 对端尚未确认的最小序号。
    pub snd_una: u32,
    /// 下一个要首次发出的序号；`snd_nxt > snd_una` 的部分是待发段。
    pub snd_nxt: u32,
    /// 发送窗口，单位段。
    pub window: u16,
    /// 对端通告的接收窗口，单位段；0 表示对端暂时收不下新数据。
    pub peer_wnd: u16,
    /// 本端接收缓存剩余容量，单位段；每个发出的段头都用它回填 `wnd`。
    pub local_rcv_wnd: u16,
    /// 最近一次发窗口探测的时刻，单位毫秒；`None` 表示还没探测过。
    pub last_wnd_probe_ms: Option<u32>,
    /// 待确认队列，按序号升序排列，队头对应 `snd_una`。
    pub buf: VecDeque<KcpSendEntry>,
    /// RTT 估计与当前重传超时。
    pub rto: KcpRto,
}

impl KcpSender {
    /// 新建发送侧状态：序号从 0 开始，窗口取 [`KCP_SND_WND`]。
    pub fn new(conv: u32) -> Self {
        Self {
            conv,
            next_sn: 0,
            snd_una: 0,
            snd_nxt: 0,
            window: KCP_SND_WND,
            peer_wnd: KCP_RCV_WND,
            local_rcv_wnd: Self::default_local_rcv_wnd(),
            last_wnd_probe_ms: None,
            buf: VecDeque::new(),
            rto: KcpRto::new(),
        }
    }

    /// 在途段数：已分配序号但尚未确认的数量。
    pub fn in_flight(&self) -> u32 {
        self.next_sn.saturating_sub(self.snd_una)
    }

    /// 还能再入队多少段；窗口满载时返回 0。
    ///
    /// 按本端窗口与对端通告取小后的有效窗口计算：对端通告 0 时这里返回 0，
    /// 调用方应当暂停灌数据，等窗口探测拿回新通告再继续。
    pub fn available_window(&self) -> usize {
        let in_flight = usize::try_from(self.in_flight()).unwrap_or(usize::MAX);
        usize::from(self.effective_window()).saturating_sub(in_flight)
    }

    /// 把用户字节按 [`KCP_MSS_BYTES`] 切片入队，返回实际接受的字节数。
    ///
    /// 窗口不足时只接受装得下的整段，剩余字节由调用方下一 tick 重试；这里
    /// 不缓存半段，避免同一份数据在内存里存两份。序号在入队时分配，状态为
    /// [`KcpSendState::Queued`]，真正发出由后续 flush 负责。
    pub fn push_payload(&mut self, bytes: &[u8], now_ms: u32) -> usize {
        if bytes.is_empty() {
            return 0;
        }
        let free = self.available_window();
        if free == 0 {
            return 0;
        }
        let total = bytes.len().div_ceil(KCP_MSS_BYTES);
        let accepted = total.min(free);
        let mut accepted_bytes = 0usize;

        for index in 0..accepted {
            let start = index * KCP_MSS_BYTES;
            let end = (start + KCP_MSS_BYTES).min(bytes.len());
            let frg = u8::try_from(total - 1 - index).unwrap_or(u8::MAX);
            self.buf.push_back(KcpSendEntry {
                sn: self.next_sn,
                frg,
                ts: now_ms,
                rto: self.rto.rto,
                xmit: 0,
                fast_ack: 0,
                payload: bytes[start..end].to_vec(),
                state: KcpSendState::Queued,
                resend_ts: now_ms,
            });
            self.next_sn = self.next_sn.wrapping_add(1);
            accepted_bytes += end - start;
        }

        accepted_bytes
    }
}
