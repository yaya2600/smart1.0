//! 桌面静止时的「静帧复用」节拍器（S11）。
//!
//! DXGI 桌面复制在画面没变化时返回 `NoChange`，不会给新纹理。
//! 如果这时什么都不送，编码器就不会产出码流，新接入的 master 端会一直
//! 黑屏，直到用户动一下鼠标。更糟的是显示器进入休眠后桌面根本不再刷新，
//! 整条链路看起来像「死了」。
//!
//! 处理办法：把上一张 NV12 纹理按低频率重复送进编码器。同一帧重复编码
//! 几乎不花 CPU/GPU（驱动会输出极小的 P 帧），但能保证：
//! - 编码器事件循环持续转动，关键时刻能吐出 IDR；
//! - 新订阅者最多等一个关键帧周期（5 秒）就能出图；
//! - 显示器休眠时画面保持最后一帧，而不是黑屏。
//!
//! 频率刻意压低到 2 fps：再快只会浪费带宽，且静止画面本来没有新信息。

use std::time::{Duration, Instant};

/// 静帧重复提交的默认间隔，单位毫秒。
///
/// 500 ms = 2 fps。静止桌面下发 2 fps 的极小 P 帧，码率可以忽略；
/// 同时保证编码器不会因为长时间没输入而被驱动挂起。
pub const IDLE_RESUBMIT_INTERVAL_MS: u64 = 500;

/// 控制「上一帧要不要再送一次」的节拍器。
///
/// 只做时间判断，不持有纹理；纹理槽位由 `ScreenStreamer` 管理。
pub struct IdleResubmitPacer {
    /// 两次重复提交之间的最小间隔。
    interval: Duration,
    /// 上一次重复提交的时刻；`None` 表示还没提交过（首次立刻允许）。
    last_at: Option<Instant>,
}

impl IdleResubmitPacer {
    /// 用指定间隔创建节拍器。
    pub fn new(interval: Duration) -> Self {
        Self { interval, last_at: None }
    }

    /// 用默认间隔（500 ms）创建节拍器。
    pub fn with_default_interval() -> Self {
        Self::new(Duration::from_millis(IDLE_RESUBMIT_INTERVAL_MS))
    }

    /// 判断此刻是否该重复提交；返回 `true` 时同时记录本次时刻。
    pub fn should_submit(&mut self, now: Instant) -> bool {
        match self.last_at {
            Some(last) if now.duration_since(last) < self.interval => false,
            _ => {
                self.last_at = Some(now);
                true
            }
        }
    }

    /// 清空节拍：重新抓到新画面后调用，下一次静止可以立刻复用。
    pub fn reset(&mut self) {
        self.last_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_call_is_allowed_immediately() {
        let mut pacer = IdleResubmitPacer::with_default_interval();
        assert!(pacer.should_submit(Instant::now()));
    }

    #[test]
    fn calls_inside_interval_are_suppressed() {
        let mut pacer = IdleResubmitPacer::new(Duration::from_millis(500));
        let start = Instant::now();
        assert!(pacer.should_submit(start));
        assert!(!pacer.should_submit(start + Duration::from_millis(100)));
        assert!(!pacer.should_submit(start + Duration::from_millis(499)));
    }

    #[test]
    fn call_after_interval_is_allowed_again() {
        let mut pacer = IdleResubmitPacer::new(Duration::from_millis(500));
        let start = Instant::now();
        assert!(pacer.should_submit(start));
        assert!(pacer.should_submit(start + Duration::from_millis(500)));
    }

    #[test]
    fn reset_allows_immediate_submit() {
        let mut pacer = IdleResubmitPacer::new(Duration::from_millis(500));
        let start = Instant::now();
        assert!(pacer.should_submit(start));
        pacer.reset();
        assert!(pacer.should_submit(start + Duration::from_millis(1)));
    }
}
