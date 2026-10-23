//! 关键帧请求策略（S3 配套）。
//!
//! 设计文档：`docs/SCREEN-STREAM-PROTOCOL.md` §4。
//!
//! H.264 的 P 帧只记录与参考帧的差异，一旦中间丢帧，接收端在下一个 IDR
//! 之前都解不出正确画面。因此关键帧请求有两条互相独立的触发路径：
//!
//! 1. **丢帧后尽快补**（[`ScreenKeyframeCause::FrameLoss`]）：参考链断了
//!    必须马上接上，否则花屏会一直持续到下一次兜底。连续丢帧合并成一次
//!    请求（默认 250 ms 内最多一次），避免抖动风暴里逐帧补 IDR 把链路压垮。
//! 2. **周期兜底**（[`ScreenKeyframeCause::PeriodicFallback`]，默认 5 秒）：
//!    链路没丢帧也可能「解不出来」（首帧没收到、解码器被重置、参考链在
//!    编码器侧重置），给它一个最迟 5 秒的自愈上限。
//!
//! 「新订阅者加入 / 暂停恢复」不属于上面两条，用 `force()` 无视间隔立即出图。
//!
//! 为什么兜底是 5 秒而不是 1 秒（带宽账，1080p30 / 5 Mbps）：
//! - IDR 约 300 KB，P 帧约 20 KB，一个 IDR 大致等于 15 个 P 帧；
//! - 5 秒一次：平均约 0.48 Mbps，占码率 10%；
//! - 2 秒一次（ryl 的取值）：约 1.2 Mbps，占 24%；
//! - 1 秒一次：约 2.4 Mbps，占近一半，明显不划算。
//!
//! 纯逻辑实现，不读系统时钟：调用方传入单调微秒时间，便于无头单测。

use std::fmt;

/// 周期兜底的关键帧间隔，单位微秒（5 秒）。
///
/// 取值理由见模块文档：覆盖「没丢帧但解不出来」的异常，同时把 IDR 的
/// 平均带宽占用控制在总码率的 10% 左右。
pub const SCREEN_KEYFRAME_FALLBACK_INTERVAL_US: u64 = 5_000_000;

/// 丢帧后补关键帧的最小间隔，单位微秒（250 毫秒）。
///
/// 一次网络抖动通常连续丢十几帧；250 ms 足够让上一轮 IDR 编码完成，
/// 又能把连续丢帧合并成一次请求。按 30 fps 算，250 ms 约等于 8 帧。
pub const SCREEN_KEYFRAME_LOSS_INTERVAL_US: u64 = 250_000;

/// 一次关键帧请求的触发原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKeyframeCause {
    /// 周期兜底到期：链路稳定时的恢复锚点。
    /// 适用场景：兜底定时器触发，没有观察到丢帧。
    PeriodicFallback,
    /// 发送队列丢弃了帧：接收端参考链已断，必须尽快补 IDR。
    /// 适用场景：`push` 返回 `DroppedOldest`（队列满、最旧帧被挤掉）。
    FrameLoss,
}

/// 关键帧请求节流器。
///
/// 两条触发路径共用「同一时刻最多一个在途请求」的约束：一个 IDR 就能让
/// 所有接收端恢复，重复请求只会浪费编码器和带宽。
pub struct ScreenKeyframeThrottle {
    /// 周期兜底的请求间隔，单位微秒。
    fallback_interval_us: u64,
    /// 丢帧补帧的请求间隔，单位微秒。
    loss_interval_us: u64,
    /// 上一次被接受请求的时间，单位微秒；从未请求过为 `None`。
    last_request_us: Option<u64>,
    /// 是否已有请求在途（等待编码器产出 IDR）。
    pending: bool,
}

impl ScreenKeyframeThrottle {
    /// 按指定间隔创建节流器。
    ///
    /// `fallback_interval_us` 是周期兜底间隔，`loss_interval_us` 是丢帧补帧
    /// 间隔。两者都为 0 表示只受「在途请求」约束（测试或特殊场景使用）。
    pub fn new(fallback_interval_us: u64, loss_interval_us: u64) -> Self {
        Self { fallback_interval_us, loss_interval_us, last_request_us: None, pending: false }
    }

    /// 请求一个关键帧；被节流拒绝时返回 `false`。
    ///
    /// 调用方按触发原因选择 `cause`，本方法据此选用对应间隔。
    pub fn request(&mut self, now_us: u64, cause: ScreenKeyframeCause) -> bool {
        // 在途请求超过一个兜底周期仍未产出 IDR，说明编码器可能没收到请求
        // （或已经卡死）。此时允许重新置位，避免一次丢失的请求让画面
        // 永久停在花屏。
        if self.pending {
            let stale = match self.last_request_us {
                Some(last) => now_us.saturating_sub(last) >= self.fallback_interval_us,
                None => true,
            };
            if !stale {
                return false;
            }
            self.pending = false;
        }

        let interval_us = match cause {
            ScreenKeyframeCause::PeriodicFallback => self.fallback_interval_us,
            ScreenKeyframeCause::FrameLoss => self.loss_interval_us,
        };
        if let Some(last) = self.last_request_us {
            if now_us.saturating_sub(last) < interval_us {
                return false;
            }
        }

        self.pending = true;
        self.last_request_us = Some(now_us);
        true
    }

    /// 无视间隔强制请求一个关键帧（新订阅者加入、暂停恢复等场景）。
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

    /// 周期兜底间隔，单位微秒。
    pub fn fallback_interval_us(&self) -> u64 {
        self.fallback_interval_us
    }

    /// 丢帧补帧间隔，单位微秒。
    pub fn loss_interval_us(&self) -> u64 {
        self.loss_interval_us
    }
}

impl Default for ScreenKeyframeThrottle {
    fn default() -> Self {
        Self::new(SCREEN_KEYFRAME_FALLBACK_INTERVAL_US, SCREEN_KEYFRAME_LOSS_INTERVAL_US)
    }
}

impl fmt::Debug for ScreenKeyframeThrottle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenKeyframeThrottle")
            .field("fallback_interval_us", &self.fallback_interval_us)
            .field("loss_interval_us", &self.loss_interval_us)
            .field("last_request_us", &self.last_request_us)
            .field("pending", &self.pending)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造默认策略的节流器，测试里反复用到。
    fn throttle() -> ScreenKeyframeThrottle {
        ScreenKeyframeThrottle::default()
    }

    #[test]
    fn default_intervals_match_documented_values() {
        let throttle = throttle();
        assert_eq!(throttle.fallback_interval_us(), 5_000_000);
        assert_eq!(throttle.loss_interval_us(), 250_000);
    }

    #[test]
    fn periodic_fallback_waits_five_seconds() {
        let mut throttle = throttle();

        assert!(
            throttle.request(0, ScreenKeyframeCause::PeriodicFallback),
            "首次兜底请求应立即通过"
        );
        assert!(throttle.take());

        assert!(
            !throttle.request(2_000_000, ScreenKeyframeCause::PeriodicFallback),
            "距上次兜底不足 5 秒应被拒绝（2 秒太密，占码率约 24%）"
        );
        assert!(
            throttle.request(5_000_000, ScreenKeyframeCause::PeriodicFallback),
            "满 5 秒后应允许下一次兜底"
        );
    }

    #[test]
    fn frame_loss_recovery_is_throttled_to_250ms() {
        let mut throttle = throttle();

        assert!(throttle.request(0, ScreenKeyframeCause::FrameLoss), "第一次丢帧应立即补");
        assert!(throttle.take(), "编码器产出 IDR 后消费在途标志");

        // 抖动期间连续丢帧：250 ms 内合并成一次请求。
        assert!(
            !throttle.request(100_000, ScreenKeyframeCause::FrameLoss),
            "100 ms 后又丢帧，应被节流合并"
        );
        assert!(
            !throttle.request(249_999, ScreenKeyframeCause::FrameLoss),
            "不足 250 ms 仍应被拒绝"
        );
        assert!(
            throttle.request(250_000, ScreenKeyframeCause::FrameLoss),
            "满 250 ms 后允许补第二个 IDR"
        );
    }

    #[test]
    fn frame_loss_does_not_wait_for_fallback() {
        let mut throttle = throttle();

        assert!(throttle.request(0, ScreenKeyframeCause::PeriodicFallback));
        assert!(throttle.take());

        // 距离上次请求只有 1 秒，兜底还差 4 秒，但丢帧必须马上补：
        // 否则接收端要花屏到第 5 秒。
        assert!(
            throttle.request(1_000_000, ScreenKeyframeCause::FrameLoss),
            "丢帧走 250 ms 间隔，不应被 5 秒兜底间隔拦住"
        );
        assert!(throttle.is_pending());
    }

    #[test]
    fn pending_request_blocks_duplicates() {
        let mut throttle = throttle();

        assert!(throttle.request(0, ScreenKeyframeCause::FrameLoss));
        assert!(
            !throttle.request(4_999_999, ScreenKeyframeCause::FrameLoss),
            "已有 IDR 在途时不重复请求，一个 IDR 就能恢复所有接收端"
        );
        assert!(throttle.take());
        assert!(!throttle.take(), "take 只能消费一次");
    }

    #[test]
    fn stale_pending_request_is_retried() {
        let mut throttle = throttle();

        assert!(throttle.request(0, ScreenKeyframeCause::FrameLoss));
        // 编码器一直没有产出 IDR：5 秒后兜底必须能重新置位，
        // 否则一次丢失的请求会让画面永久停在花屏。
        assert!(
            throttle.request(5_000_000, ScreenKeyframeCause::PeriodicFallback),
            "在途请求超过兜底周期应视为失效并重新请求"
        );
        assert!(throttle.is_pending());
    }

    #[test]
    fn force_bypasses_both_intervals() {
        let mut throttle = throttle();

        assert!(throttle.request(0, ScreenKeyframeCause::PeriodicFallback));
        assert!(throttle.take());

        assert!(throttle.force(), "新订阅者加入应立即请求 IDR，无视 5 秒间隔");
        assert!(!throttle.force(), "已有请求在途时不重复置位");
        assert!(throttle.take());
    }

    #[test]
    fn handles_clock_regression_without_panic() {
        let mut throttle = throttle();
        assert!(throttle.request(5_000_000, ScreenKeyframeCause::PeriodicFallback));
        assert!(throttle.take());
        // QPC 正常情况下单调；这里验证时间回退时 saturating_sub 不 panic，
        // 且仍按「距上次请求不足间隔」拒绝，直到时间追平 last + interval。
        assert!(!throttle.request(1_000_000, ScreenKeyframeCause::PeriodicFallback));
        assert!(!throttle.request(5_500_000, ScreenKeyframeCause::PeriodicFallback));
        assert!(throttle.request(10_000_000, ScreenKeyframeCause::PeriodicFallback));
    }
}
