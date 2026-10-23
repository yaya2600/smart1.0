//! 关键帧请求节流（S3 配套策略）。
//!
//! 设计文档：`docs/SCREEN-STREAM-PROTOCOL.md` §4。
//!
//! 为什么需要这个模块：H.264 的 P 帧依赖前面的参考帧，发送队列丢掉任何一帧，
//! 接收端在下一个关键帧（IDR）之前都无法正确解码。但「丢一帧就补一个 IDR」
//! 不划算：
//!
//! - 1080p 低延迟编码下，IDR 通常是 P 帧的 4~20 倍（150~400 KB vs 8~35 KB）；
//! - 按 6 Mbps（750 KB/s）链路算，一个 300 KB 的 IDR 要吃掉约 400 ms 的带宽；
//! - 连续丢帧说明链路已经不够用，此时逐帧补 IDR 会形成
//!   「丢帧 -> 补 IDR -> 更拥塞 -> 再丢帧」的正反馈。
//!
//! 因此策略是「按需 + 节流」：
//! 1. 同一时刻最多一个请求在途；
//! 2. 默认 1 秒内最多请求一次；
//! 3. 新订阅者加入、暂停后恢复用 `force()` 立即出图；
//! 4. 接收端发现 `frame_seq` 跳号时，可通过 WS 主动发 `request_keyframe`。
//!
//! 纯逻辑实现，不读系统时钟：调用方传入单调微秒时间，便于无头单测。

use std::fmt;

/// 默认关键帧请求最小间隔，单位微秒（1 秒）。
///
/// 取值理由见模块文档：把最坏情况下的关键帧开销压到链路预算的可控范围，
/// 同时保证接收端最多冻结约 1 秒就能恢复。
pub const SCREEN_KEYFRAME_MIN_INTERVAL_US: u64 = 1_000_000;

/// 关键帧请求节流器。
pub struct ScreenKeyframeThrottle {
    /// 两次请求之间的最小间隔，单位微秒。0 表示只受「在途请求」限制。
    min_interval_us: u64,
    /// 上一次被接受请求的时间，单位微秒；从未请求过为 `None`。
    last_request_us: Option<u64>,
    /// 是否已有请求在途（等待编码器产出 IDR）。
    pending: bool,
}

impl ScreenKeyframeThrottle {
    /// 按指定最小间隔创建节流器。
    pub fn new(min_interval_us: u64) -> Self {
        Self { min_interval_us, last_request_us: None, pending: false }
    }

    /// 请求一个关键帧；被节流拒绝时返回 `false`。
    pub fn request(&mut self, now_us: u64) -> bool {
        if self.pending {
            return false;
        }
        if let Some(last) = self.last_request_us {
            if now_us.saturating_sub(last) < self.min_interval_us {
                return false;
            }
        }
        self.pending = true;
        self.last_request_us = Some(now_us);
        true
    }

    /// 无视节流强制请求一个关键帧（新订阅者加入、暂停恢复等场景）。
    ///
    /// 返回 `true` 表示本次调用置位了请求；已经有一个在途请求时返回 `false`，
    /// 因为编码器本来就会产出一个 IDR，不需要重复要求。
    pub fn force(&mut self) -> bool {
        if self.pending {
            return false;
        }
        self.pending = true;
        true
    }

    /// 取走「有请求在途」标志：编码器开始产出关键帧后调用。
    pub fn take(&mut self) -> bool {
        std::mem::replace(&mut self.pending, false)
    }

    /// 当前是否有请求在途。
    pub fn is_pending(&self) -> bool {
        self.pending
    }
}

impl Default for ScreenKeyframeThrottle {
    fn default() -> Self {
        Self::new(SCREEN_KEYFRAME_MIN_INTERVAL_US)
    }
}

impl fmt::Debug for ScreenKeyframeThrottle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenKeyframeThrottle")
            .field("min_interval_us", &self.min_interval_us)
            .field("last_request_us", &self.last_request_us)
            .field("pending", &self.pending)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_first_request_then_blocks_within_interval() {
        let mut throttle = ScreenKeyframeThrottle::new(SCREEN_KEYFRAME_MIN_INTERVAL_US);

        assert!(throttle.request(0), "首次请求应立即通过");
        assert!(throttle.is_pending());

        // 在途请求未消费前，即便过了间隔也不能再发。
        assert!(!throttle.request(2_000_000), "同一时刻只允许一个请求在途");
        assert!(throttle.take());
        assert!(!throttle.take(), "take 只能消费一次");

        assert!(!throttle.request(500_000), "距上次请求不足 1 秒应被拒绝");
        assert!(throttle.request(1_000_000), "满 1 秒后应允许再次请求");
    }

    #[test]
    fn zero_interval_only_limits_in_flight_requests() {
        let mut throttle = ScreenKeyframeThrottle::new(0);
        assert!(throttle.request(0));
        assert!(!throttle.request(0), "在途请求仍然互斥");
        assert!(throttle.take());
        assert!(throttle.request(0), "间隔为 0 时消费后可立即再请求");
    }

    #[test]
    fn force_bypasses_interval_for_new_subscriber() {
        let mut throttle = ScreenKeyframeThrottle::new(SCREEN_KEYFRAME_MIN_INTERVAL_US);
        assert!(throttle.request(0));
        assert!(throttle.take());

        assert!(throttle.force(), "新订阅者加入应立即请求 IDR");
        assert!(!throttle.force(), "已有请求在途时不重复置位");
        assert!(throttle.take());
    }

    #[test]
    fn handles_clock_regression_without_panic() {
        let mut throttle = ScreenKeyframeThrottle::new(SCREEN_KEYFRAME_MIN_INTERVAL_US);
        assert!(throttle.request(5_000_000));
        assert!(throttle.take());
        // QPC 正常情况下单调；这里验证时间回退时 saturating_sub 不 panic，
        // 且仍按「距上次请求不足间隔」拒绝，直到时间追平 last + interval。
        assert!(!throttle.request(1_000_000));
        assert!(!throttle.request(5_500_000));
        assert!(throttle.request(6_000_000));
    }
}
