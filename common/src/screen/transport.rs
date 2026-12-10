//! SmartLink 屏幕 UDP 传输层的「纯逻辑」部分。
//!
//! 这一层不创建 socket、不 `await`、不持有 tokio 运行时，只负责三件事：
//! 1. 把 [`std::time::Instant`] 换算成通道状态机要求的微秒读数；
//! 2. 给出收包缓冲区长度常量，保证满尺寸数据报不会被内核截断；
//! 3. 把「推进时钟 + 取走待发数据报」合成一拍，供两侧 socket 循环直接调用。
//!
//! 真正的 `UdpSocket::recv_from` / `send_to` 循环放在 teamserver 与 agent
//! 各自的 crate 里，因为两边的生命周期、日志字段和密钥来源不同；共享的
//! 状态推进逻辑留在这里，避免协议理解分叉。

use std::time::Instant;

use super::channel::ChannelAction;
use super::channel::ScreenChannel;

/// UDP 收包缓冲区长度，单位字节。
///
/// 满尺寸屏幕数据报 = 18 字节头 + 1200 字节载荷 = 1218 字节
/// （见 [`super::udp_header::SCREEN_UDP_MAX_DATAGRAM_LEN`]）。这里取 2048 字节，留出余量给
/// 内核可能附带的数据，同时保证不会把满包截断。内核在缓冲区小于数据报时
/// **静默截断**，截断后的包解密必然失败，所以这个值不允许下调到 1218 以下。
pub const SCREEN_UDP_RECV_BUFFER_LEN: usize = 2048;

/// 单次 `poll` 之后允许的最长睡眠时长，单位微秒（1 秒）。
///
/// `ScreenChannel::next_deadline_us` 在空闲时给出的是 10 秒保活间隔；
/// socket 循环本来就靠 `recv_from` 唤醒，这里再压一道上限，避免系统休眠
/// 或时钟跳变导致循环长时间不推进重组表。
pub const SCREEN_TRANSPORT_MAX_WAIT_US: u64 = 1_000_000;

/// 单次 `poll` 之后的最短睡眠时长，单位微秒（1 毫秒）。
///
/// 仅用于兜底：当时钟读数已经越过建议时刻时，`saturating_sub` 会得到 0，
/// 直接把它交给 `tokio::time::sleep` 会退化成忙等。1 毫秒的下限足以让出
/// 调度器，又不会错过 30 毫秒的 FEC 解码时限。
pub const SCREEN_TRANSPORT_MIN_WAIT_US: u64 = 1_000;

/// 一拍 `poll_cycle` 的产出。
#[derive(Debug)]
pub struct ScreenPollCycle {
    /// 待写入 socket 的数据报，顺序即发送顺序；空表示本轮没有要发的包。
    pub outgoing: Vec<Vec<u8>>,
    /// 本轮产生的上层事件：交付帧、丢帧、IDR 请求、对端判死、协议错误。
    pub actions: Vec<ChannelAction>,
}

/// 单调时钟：把 `Instant` 原点换算成通道状态机使用的微秒计数。
///
/// 通道内部的保活、重组时限、IDR 退避全部只比较相对微秒值，因此这里
/// 只要保证同一进程内单调递增即可，不需要和墙上时间对齐。
#[derive(Debug, Clone, Copy)]
pub struct ScreenClock {
    /// 微秒计数的零点；创建后不再改变。
    origin: Instant,
}

impl ScreenClock {
    /// 以「现在」为零点创建时钟。
    pub fn new() -> Self {
        Self { origin: Instant::now() }
    }

    /// 以调用方指定的时刻为零点创建时钟。
    ///
    /// 测试用它把零点往前挪，从而在不睡眠的情况下得到可控的读数。
    pub fn origin_at(origin: Instant) -> Self {
        Self { origin }
    }

    /// 当前读数，单位微秒。
    ///
    /// 超过 `u64` 表示范围（约 58 万年）时饱和到 `u64::MAX`，不 panic。
    pub fn now_us(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

impl Default for ScreenClock {
    /// 与 [`ScreenClock::new`] 等价，方便在 `Default` 约束里直接使用。
    fn default() -> Self {
        Self::new()
    }
}

/// 推进一拍通道状态机，并取走本轮所有待发数据报。
///
/// 调用顺序固定为「先 `poll` 再 `poll_outgoing`」：`poll` 可能产出 NACK、
/// 保活包和超时事件，这些数据报必须和待发队列一起取走；反过来先取发件箱
/// 就会把本轮新生成的包留到下一拍，增加一个轮询刻度的延迟。
pub fn poll_cycle(channel: &mut ScreenChannel, now_us: u64) -> ScreenPollCycle {
    let actions = channel.poll(now_us);
    let outgoing = channel.poll_outgoing();
    ScreenPollCycle { outgoing, actions }
}

/// 计算下一次 `poll` 之前应该睡多久，单位微秒。
///
/// 结果被夹在 [`SCREEN_TRANSPORT_MIN_WAIT_US`] 与
/// [`SCREEN_TRANSPORT_MAX_WAIT_US`] 之间：下限防忙等，上限防长时间不推进
/// 状态机。socket 循环拿到这个值后直接构造 `tokio::time::sleep`。
pub fn next_wait_us(channel: &ScreenChannel, now_us: u64) -> u64 {
    // `next_deadline_us` 当前恒为 `Some`，但接口是 `Option`，这里按最坏
    // 情况处理：拿不到建议时刻就按上限睡，等待 socket 事件唤醒。
    let wait_us = channel
        .next_deadline_us(now_us)
        .map(|deadline_us| deadline_us.saturating_sub(now_us))
        .unwrap_or(SCREEN_TRANSPORT_MAX_WAIT_US);
    wait_us.clamp(SCREEN_TRANSPORT_MIN_WAIT_US, SCREEN_TRANSPORT_MAX_WAIT_US)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screen::udp_header::SCREEN_UDP_MAX_DATAGRAM_LEN;
    use std::time::Duration;

    /// 测试用 agent 编号，取非零值避免「0 恰好通过」。
    const AGENT_ID: u32 = 21;

    /// 通道起点，取非零值避免「初值 0 恰好通过」。
    const T0_US: u64 = 3_000_000;

    /// 32 字节会话密钥，测试不追求随机性。
    fn session_key() -> [u8; 32] {
        [0x5A; 32]
    }

    /// 建一条测试通道。
    fn make_channel() -> ScreenChannel {
        ScreenChannel::new(AGENT_ID, &session_key(), T0_US).unwrap()
    }

    /// 造一段可区分内容的测试帧。
    fn frame_of(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| seed.wrapping_add(i as u8)).collect()
    }

    #[test]
    fn recv_buffer_is_larger_than_a_full_size_datagram() {
        // 缓冲区必须能装下满尺寸数据报，否则内核截断后解密必然失败。
        const { assert!(SCREEN_UDP_RECV_BUFFER_LEN > SCREEN_UDP_MAX_DATAGRAM_LEN) };
    }

    #[test]
    fn clock_reads_microseconds_from_its_origin() {
        // 把零点挪到 250 毫秒前，读数必须至少是 250 000 微秒；
        // 不依赖 sleep，Windows 上也不会有计时器精度抖动。
        let clock = ScreenClock::origin_at(Instant::now() - Duration::from_millis(250));
        assert!(clock.now_us() >= 250_000);
    }

    #[test]
    fn clock_readings_never_go_backwards() {
        let clock = ScreenClock::new();
        let first = clock.now_us();
        let second = clock.now_us();
        assert!(second >= first);
    }

    #[test]
    fn poll_cycle_drains_every_datagram_of_a_sent_frame() {
        let mut channel = make_channel();
        // 2048 字节 P 帧走 RS(11,2)：11 片数据 + 2 片校验 = 13 个数据报，
        // 与 channel.rs 里的分片数断言保持一致。
        channel.send_frame(&frame_of(2048, 0x10), false, T0_US).unwrap();

        let cycle = poll_cycle(&mut channel, T0_US);
        assert_eq!(cycle.outgoing.len(), 13);
        // 首发帧不产生上层事件，事件列表必须为空。
        assert!(cycle.actions.is_empty());

        // 发件箱已经排空，同一时刻再取一拍应当什么都没有。
        let second = poll_cycle(&mut channel, T0_US);
        assert!(second.outgoing.is_empty());
    }

    #[test]
    fn poll_cycle_on_idle_channel_produces_no_datagrams() {
        let mut channel = make_channel();
        let cycle = poll_cycle(&mut channel, T0_US);
        // 距上次发送不足 10 秒，保活不会触发。
        assert!(cycle.outgoing.is_empty());
        assert!(cycle.actions.is_empty());
    }

    #[test]
    fn next_wait_is_capped_and_never_zero() {
        let channel = make_channel();
        // 空闲通道的原始建议是 10 秒保活间隔，必须被压到上限 1 秒。
        assert_eq!(next_wait_us(&channel, T0_US), SCREEN_TRANSPORT_MAX_WAIT_US);

        // 传入已经越过的时刻，saturating_sub 得到 0，必须被抬到下限 1 毫秒。
        let deadline_us = channel.next_deadline_us(T0_US).unwrap();
        assert_eq!(next_wait_us(&channel, deadline_us), SCREEN_TRANSPORT_MIN_WAIT_US);
    }
}
