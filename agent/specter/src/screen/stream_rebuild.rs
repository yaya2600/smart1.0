//! 桌面复制会话失效后的重试节拍（S11 修复）。
//!
//! DXGI 在锁屏、切分辨率、UAC 安全桌面、远程会话切换时会返回
//! `DXGI_ERROR_ACCESS_LOST`。这个状态可能持续很久（例如整晚锁屏），
//! 因此不能靠主循环每 33 ms 重建一次整条管道：
//! - 每次重建都会创建 D3D11 设备、NV12 纹理和 Media Foundation 编码器；
//! - 驱动在短时间反复创建设备时不会及时回收显存，实测可把进程内存
//!   推到几十 GB，随后编码器初始化报 `E_OUTOFMEMORY`；
//! - 会话失效期间本来就没有画面可推，高频重试没有任何收益。
//!
//! 这里只做纯时间判断，不持有任何 COM 对象，便于单元测试。

use std::time::{Duration, Instant};

/// 首次重试前的等待时间，单位秒。
///
/// 2 秒足够覆盖「临时 UAC 切换、分辨率抖动」这类短时失效，又不会让
/// 一次普通失效把画面卡住太久。
const DEFAULT_REBUILD_BASE_DELAY: Duration = Duration::from_secs(2);

/// 重试等待时间的上限，单位秒。
///
/// 长时间锁屏时保持每 30 秒探测一次即可；再长会影响解锁后的恢复速度。
const DEFAULT_REBUILD_MAX_DELAY: Duration = Duration::from_secs(30);

/// 指数退避最多翻倍多少次。
///
/// 2 秒翻 4 次即 32 秒，已经被 30 秒上限截断；继续移位没有意义，
/// 还会在大失败次数下产生无意义的计算。
const MAX_BACKOFF_SHIFT: u32 = 4;

/// 桌面复制重建节拍器。
pub struct RebuildBackoff {
    /// 首次重试等待时间。
    base_delay: Duration,
    /// 重试等待时间上限。
    max_delay: Duration,
    /// 连续失效次数；成功抓到帧后归零。
    consecutive_failures: u32,
    /// 下一次允许重试的时刻；`None` 表示当前允许。
    next_allowed_at: Option<Instant>,
}

impl RebuildBackoff {
    /// 用指定参数创建节拍器。
    ///
    /// `base_delay` 必须大于 0；传入 0 会让主循环退回每拍重试，
    /// 因此这里统一夹到至少 1 毫秒。
    pub fn new(base_delay: Duration, max_delay: Duration) -> Self {
        let base_delay = base_delay.max(Duration::from_millis(1));
        let max_delay = max_delay.max(base_delay);
        Self { base_delay, max_delay, consecutive_failures: 0, next_allowed_at: None }
    }

    /// 用默认参数（2 秒起、30 秒封顶）创建节拍器。
    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_REBUILD_BASE_DELAY, DEFAULT_REBUILD_MAX_DELAY)
    }

    /// 距离下一次允许重试还有多久；已允许时返回 0。
    pub fn remaining(&self, now: Instant) -> Duration {
        self.next_allowed_at
            .map(|deadline| deadline.saturating_duration_since(now))
            .unwrap_or(Duration::ZERO)
    }

    /// 记录一次重建尝试，并返回本次之后要等待多久。
    ///
    /// 无论重绑成功还是失败都要调用：重绑成功并不代表会话真的恢复，
    /// 下一次 `AcquireNextFrame` 仍可能立刻返回 `ACCESS_LOST`。只有真正
    /// 抓到帧（或明确返回「无变化」）才能调用 [`Self::record_success`]。
    pub fn record_retry(&mut self, now: Instant) -> Duration {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let shift = self.consecutive_failures.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
        // 2 秒基数下最大移 4 位，不会把 Duration 乘到溢出。
        let multiplier = 1u32 << shift;
        let delay = self.base_delay.saturating_mul(multiplier).min(self.max_delay);
        self.next_allowed_at = Some(now + delay);
        delay
    }

    /// 会话确认恢复：清零连续失效次数，下一次失效可立即重试。
    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.next_allowed_at = None;
    }

    /// 当前连续失效次数，用于日志与测试。
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 初始状态必须允许立即重试，否则第一次失效会被无故拖延。
    #[test]
    fn first_retry_is_allowed_immediately() {
        let backoff = RebuildBackoff::with_defaults();
        assert_eq!(backoff.remaining(Instant::now()), Duration::ZERO);
    }

    /// 第一次记录后等待 2 秒，提前 1 毫秒不允许。
    #[test]
    fn first_retry_waits_base_delay() {
        let mut backoff = RebuildBackoff::new(Duration::from_secs(2), Duration::from_secs(30));
        let now = Instant::now();
        assert_eq!(backoff.record_retry(now), Duration::from_secs(2));
        assert!(!backoff.remaining(now + Duration::from_millis(1999)).is_zero());
        assert_eq!(backoff.remaining(now + Duration::from_secs(2)), Duration::ZERO);
    }

    /// 连续失效必须指数退避，并在 30 秒封顶。
    #[test]
    fn retry_delay_grows_exponentially_and_caps() {
        let mut backoff = RebuildBackoff::new(Duration::from_secs(2), Duration::from_secs(30));
        let now = Instant::now();
        let delays: Vec<u64> = (0..7).map(|_| backoff.record_retry(now).as_secs()).collect();
        assert_eq!(delays, vec![2, 4, 8, 16, 30, 30, 30]);
    }

    /// 确认恢复后，连续次数和等待时间都必须清零。
    #[test]
    fn success_resets_backoff() {
        let mut backoff = RebuildBackoff::new(Duration::from_secs(2), Duration::from_secs(30));
        let now = Instant::now();
        backoff.record_retry(now);
        backoff.record_retry(now);
        assert_eq!(backoff.consecutive_failures(), 2);
        backoff.record_success();
        assert_eq!(backoff.consecutive_failures(), 0);
        assert_eq!(backoff.remaining(now), Duration::ZERO);
    }

    /// 基数传 0 时必须夹到 1 毫秒，绝不能退回每拍重试。
    #[test]
    fn zero_base_delay_is_clamped() {
        let mut backoff = RebuildBackoff::new(Duration::ZERO, Duration::from_secs(30));
        let now = Instant::now();
        assert_eq!(backoff.record_retry(now), Duration::from_millis(1));
    }
}
