//! SmartLink 屏幕传输保活计时器。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §4.5（NAT 保活 / 死链判定）。
//!
//! 公网 UDP 场景下有三件事必须靠心跳兜住：
//! 1. NAT 映射在空闲几十秒后会被回收，需要周期性发包续命；
//! 2. 链路已经断了但本地 socket 毫无感知（UDP 没有 RST），只能靠对端
//!    回包缺失来判死；
//! 3. 对端进程卡死时，发送端会一直往黑洞里灌视频流，必须及时停机。
//!
//! 本模块只做**计时**：不读系统时钟、不碰 socket、不决定包怎么发。所有
//! 时间点由调用方以 `now_us`（单调递增的微秒数）传入，因此可以在单测里
//! 精确到微秒地验证边界，不依赖 `sleep`，也不会出现测试抖动。
//!
//! 心跳包本身走 [`ScreenUdpDatagramType::KeepAlive`]（类型值 3），载荷为空，
//! 与视频数据共用 18 字节包头，接收端收到后先刷新对端活跃时刻再丢弃。
//!
//! [`ScreenUdpDatagramType::KeepAlive`]: crate::screen::udp_header::ScreenUdpDatagramType::KeepAlive

/// 保活包的发送间隔，单位微秒（10 秒）。
///
/// 取 10 秒而不是更短：常见家用 NAT 的 UDP 映射存活时间普遍在 30 秒以上，
/// 10 秒留足三次余量；同时 1080p30 的媒体流量本身就在持续发包，
/// 真正空闲到需要心跳的场景很少，10 秒一次的开销可以忽略。
pub const SCREEN_KEEPALIVE_INTERVAL_US: u64 = 10_000_000;

/// 连续多少个发送间隔收不到对端任何数据报就判定链路死亡。
///
/// 文档口径是「3 次未回判死」。丢一个 UDP 包在网络抖动时很常见，
/// 一次没收到就断链会误杀；容忍两次连续丢失仍然比 TCP 的重传等待快。
pub const SCREEN_KEEPALIVE_MISSED_INTERVALS: u64 = 3;

/// 判定对端死亡的静默时长，单位微秒（30 秒）。
///
/// 由间隔 × 容忍次数推导，不单独写死 30_000_000：以后只调间隔时，
/// 判死阈值会自动跟着走，不会出现「间隔改了、超时忘了改」的错配。
pub const SCREEN_KEEPALIVE_TIMEOUT_US: u64 =
    SCREEN_KEEPALIVE_INTERVAL_US * SCREEN_KEEPALIVE_MISSED_INTERVALS;

/// 单向保活计时器，发送方向与接收方向各持有一个。
///
/// 发送方向只需要回答「现在该不该发心跳」，接收方向只需要回答
/// 「对端还活着吗」。把两个方向放在同一个结构里会导致发送节奏被
/// 对端回包带偏（对端一直回包就永远不主动发心跳），所以拆开更简单。
///
/// 典型用法（agent 侧发送方向）：
///
/// ```text
/// if timer.should_send(now) {
///     send_keepalive()?;
///     timer.on_send(now);
/// }
/// // 发任何数据报之后也要调 on_send，避免刚发完视频又补一个心跳
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepAliveTimer {
    /// 最近一次从本端发出数据报的时刻，单位微秒，单调时钟。
    ///
    /// 语义是「本端最后一次出声」，视频数据包、NACK、IDR 请求和心跳
    /// 都算。本端有话可说时就不必额外发心跳。
    last_local_send_us: u64,
    /// 最近一次收到对端数据报的时刻，单位微秒，单调时钟。
    ///
    /// 语义是「对端最后一次出声」；会话建立时刻作为初值，
    /// 这样握手刚完成就查询不会立刻得到「已死亡」。
    last_peer_activity_us: u64,
}

impl KeepAliveTimer {
    /// 以会话建立的时刻创建计时器，单位微秒。
    ///
    /// 两个方向都从 `now_us` 起算：刚建立会话时不应立刻发心跳，
    /// 也不应立刻判定对端失联。传入的必须是单调时钟读数，
    /// 否则回拨会让 `saturating_sub` 一直返回 0，心跳永远发不出去。
    pub const fn new(now_us: u64) -> Self {
        Self { last_local_send_us: now_us, last_peer_activity_us: now_us }
    }

    /// 现在是否该发心跳。
    ///
    /// 判定条件是「距上次本端发包已满一个间隔」，因此持续有数据流量时
    /// 永远不会返回 true —— 数据包本身就是保活，重复补心跳只是浪费。
    pub const fn should_send(&self, now_us: u64) -> bool {
        now_us.saturating_sub(self.last_local_send_us) >= SCREEN_KEEPALIVE_INTERVAL_US
    }

    /// 记录本端刚刚发出一个数据报（心跳或任意数据包）。
    ///
    /// 调用方应在 `sendto` 成功之后立刻调用，而不是发之前：发送失败
    /// 不该被算作「已经出过声」，否则失败重试要再等 10 秒。
    pub fn on_send(&mut self, now_us: u64) {
        self.last_local_send_us = now_us;
    }

    /// 记录刚刚收到对端任意一个数据报。
    ///
    /// 收到数据、NACK、IDR 请求或心跳都要调；只认心跳会漏掉「对端在
    /// 发数据但心跳被丢」的情况，判死偏保守。
    pub fn on_received(&mut self, now_us: u64) {
        self.last_peer_activity_us = now_us;
    }

    /// 对端是否仍然存活（静默时长未达判死阈值）。
    ///
    /// 注意这是「还没到判死时间」，不等于「链路健康」：连续丢包的链路
    /// 在被判死之前也可能什么都收不到，调用方应同时用解码失败率等指标
    /// 做降码率处理。本函数只负责最终停机的兜底。
    pub const fn peer_alive(&self, now_us: u64) -> bool {
        now_us.saturating_sub(self.last_peer_activity_us) < SCREEN_KEEPALIVE_TIMEOUT_US
    }

    /// 距离下一次该发心跳还有多少微秒，已到期返回 0。
    ///
    /// 给事件循环计算 `poll` 超时用：调用方拿它和「下一帧编码时刻」
    /// 取较小值，就不必为了保活单独开一个定时器线程。
    pub const fn time_until_next_send(&self, now_us: u64) -> u64 {
        self.last_local_send_us.saturating_add(SCREEN_KEEPALIVE_INTERVAL_US).saturating_sub(now_us)
    }

    /// 距上次收到对端数据报过去了多少微秒。
    ///
    /// 仅用于日志与统计（例如「静默 21s」），判定逻辑请用 [`Self::peer_alive`]。
    pub const fn time_since_last_received(&self, now_us: u64) -> u64 {
        now_us.saturating_sub(self.last_peer_activity_us)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screen::udp_header::{ScreenUdpDatagramType, ScreenUdpHeader};

    /// 会话起点取一个非零值，避免把「初值 0」当成正常时间导致的假通过。
    const T0: u64 = 1_700_000_000_000_000;

    /// 恰好一个间隔后应当发心跳，差 1 微秒则不发。
    #[test]
    fn send_deadline_is_exact() {
        let timer = KeepAliveTimer::new(T0);
        assert!(!timer.should_send(T0 + SCREEN_KEEPALIVE_INTERVAL_US - 1));
        assert!(timer.should_send(T0 + SCREEN_KEEPALIVE_INTERVAL_US));
    }

    /// 发包后计时归零，下一个间隔重新起算。
    #[test]
    fn on_send_restarts_interval() {
        let mut timer = KeepAliveTimer::new(T0);
        let fired_at = T0 + SCREEN_KEEPALIVE_INTERVAL_US;
        assert!(timer.should_send(fired_at));
        timer.on_send(fired_at);
        assert!(!timer.should_send(fired_at));
        assert!(timer.should_send(fired_at + SCREEN_KEEPALIVE_INTERVAL_US));
    }

    /// 视频数据包同样刷新发送时刻，不额外补心跳。
    #[test]
    fn data_traffic_suppresses_keepalive() {
        let mut timer = KeepAliveTimer::new(T0);
        // 每 3 秒一帧，持续 30 秒，全程不该触发心跳。
        let mut now = T0;
        for _ in 0..10 {
            now += 3_000_000;
            timer.on_send(now);
            assert!(!timer.should_send(now));
        }
    }

    /// 静默到第 30 秒判死，前 1 微秒仍算存活。
    #[test]
    fn peer_death_threshold_is_exact() {
        let timer = KeepAliveTimer::new(T0);
        let timeout = SCREEN_KEEPALIVE_TIMEOUT_US;
        assert!(timer.peer_alive(T0 + timeout - 1));
        assert!(!timer.peer_alive(T0 + timeout));
    }

    /// 收到任何包都会把判死计时向后推。
    #[test]
    fn on_received_extends_peer_liveness() {
        let mut timer = KeepAliveTimer::new(T0);
        let recv_at = T0 + SCREEN_KEEPALIVE_TIMEOUT_US - 1;
        timer.on_received(recv_at);
        assert!(timer.peer_alive(recv_at));
        assert!(timer.peer_alive(recv_at + SCREEN_KEEPALIVE_TIMEOUT_US - 1));
        assert!(!timer.peer_alive(recv_at + SCREEN_KEEPALIVE_TIMEOUT_US));
    }

    /// 时钟回拨（`now` 小于上次记录）不得 panic，也不得误判。
    #[test]
    fn clock_rollback_is_tolerated() {
        let mut timer = KeepAliveTimer::new(T0);
        timer.on_send(T0 + 5_000_000);
        timer.on_received(T0 + 5_000_000);
        // 回拨到 1 秒：饱和减法得到 0，既不发心跳也不判死。
        assert!(!timer.should_send(T0 + 1_000_000));
        assert!(timer.peer_alive(T0 + 1_000_000));
        // 上次发送在 T0+5s，下一次该发是 T0+15s；回拨到 T0+1s 后还剩 14s。
        assert_eq!(
            timer.time_until_next_send(T0 + 1_000_000),
            SCREEN_KEEPALIVE_INTERVAL_US + 4_000_000
        );
        assert_eq!(timer.time_since_last_received(T0 + 1_000_000), 0);
    }

    /// 下一个发送时刻在到期后稳定返回 0，便于事件循环直接当超时用。
    #[test]
    fn next_send_countdown_saturates_at_zero() {
        let timer = KeepAliveTimer::new(T0);
        assert_eq!(timer.time_until_next_send(T0), SCREEN_KEEPALIVE_INTERVAL_US);
        assert_eq!(timer.time_until_next_send(T0 + SCREEN_KEEPALIVE_INTERVAL_US), 0);
        assert_eq!(timer.time_until_next_send(T0 + SCREEN_KEEPALIVE_INTERVAL_US * 5), 0);
    }

    /// 判死阈值必须等于间隔 × 容忍次数，防止只改其中一个常量。
    #[test]
    fn timeout_matches_interval_times_missed() {
        assert_eq!(
            SCREEN_KEEPALIVE_TIMEOUT_US,
            SCREEN_KEEPALIVE_INTERVAL_US * SCREEN_KEEPALIVE_MISSED_INTERVALS
        );
    }

    /// 心跳包用 KeepAlive 类型、空载荷、单分片，能被对端按正常包头解析。
    #[test]
    fn keepalive_datagram_round_trips() {
        let header =
            ScreenUdpHeader::new(ScreenUdpDatagramType::KeepAlive, 0, 0x1122_3344, 0, 0, 1);
        let mut out = [0u8; crate::screen::udp_header::SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut out).unwrap();
        let (parsed, payload) = ScreenUdpHeader::parse(&out).unwrap();
        assert_eq!(parsed.datagram_type, ScreenUdpDatagramType::KeepAlive);
        assert_eq!(parsed.agent_id, 0x1122_3344);
        assert!(payload.is_empty());
    }
}
