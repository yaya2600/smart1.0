//! 桌面静止时的「静帧复送」节拍器（S11）。
//!
//! DXGI / WGC 在画面没有变化时返回 `NoChange`，不会给新纹理。如果这时
//! 什么都不送，编码器就不会产出码流，新接入的 master 端会一直黑屏，
//! 直到用户动一下鼠标；显示器休眠后桌面根本不再刷新，整条链路看起来
//! 像「死了」。
//!
//! 处理模型对齐 rustdesk `static_refresh.rs`：
//! - 真实新帧编码成功后才打开复送窗口（`source_ready`）；
//! - 第一次复送至少等 100 ms，让接收端先确认画面静止；
//! - 之后按目标帧间隔复送，最高 30 fps；
//! - 连续复送 60 帧后停止，不再空烧编码器；
//! - 任意真实新帧到达立即清零重开；
//! - 连续 3 次编码失败或 100 次「成功但无输出」时熔断，等新帧重置。
//!
//! 复送帧数上限按编码后端分档：AMD/AMF 取 rustdesk `(H.264, Amf)` 的
//! 平衡档 170 帧，其余路径保持 60 帧。Specter 只有 H.264，因此不做
//! AV1 / VP8 / VP9 分支。

use std::time::{Duration, Instant};

/// 首次复送前的等待时长，单位毫秒。
///
/// 出处：rustdesk `static_refresh.rs` 的 `INITIAL_REPEAT_INTERVAL`。
/// 静止瞬间先让接收端看到最后一帧稳定下来，再开始补送。
pub const INITIAL_REPEAT_INTERVAL_MS: u64 = 100;

/// 复送帧率的硬上限，单位 fps。
///
/// 出处：rustdesk `MAX_REPEAT_FPS`。目标帧率再高也不按更高频率补送，
/// 否则静止画面会白占带宽。
pub const MAX_REPEAT_FPS: u32 = 30;

/// 连续编码失败达到该次数后停止复送。
///
/// 出处：rustdesk `MAX_REPEAT_FAILURES`。驱动连续报错通常意味着需要
/// 重建编码器，继续补送只会刷屏。
pub const MAX_REPEAT_FAILURES: u32 = 3;

/// 连续「编码成功但没有码流输出」达到该次数后停止复送。
///
/// 出处：rustdesk `MAX_REPEAT_NO_OUTPUTS`。AMD VCE 会跳过重复画面、
/// 只给事件不给数据；连续太多次说明编码器不接受这类输入。
pub const MAX_REPEAT_NO_OUTPUTS: u32 = 100;

/// H.264 平衡档的复送帧数上限，单位帧。
///
/// 出处：rustdesk `max_repeat_frames`（H.264 / quality >= BR_BALANCED
/// 时返回 60）。补送 60 帧约 2 秒，足够覆盖接收端重建参考链。
pub const H264_REPEAT_LIMIT: u32 = 60;

/// AMD/AMF 硬件编码器的复送帧数上限，单位帧。
///
/// 出处：rustdesk `max_repeat_frames` 中 `(H264, Amf)` 的平衡档取值
/// `(150, 150, 170, 110)` 第三项。AMD VCE 对重复画面更宽容、驱动内部
/// 缓冲更深，4K 宽屏下 60 帧窗口不足以覆盖接收端重建参考链。
pub const AMF_REPEAT_LIMIT: u32 = 170;

/// 桌面静止时控制「上一帧要不要再送一次」的节拍与熔断状态。
///
/// 只做状态判断，不持有纹理；纹理槽位由 `ScreenStreamer` 管理。
pub struct StaticRefreshPacer {
    /// 上一次编码动作（真实帧或复送帧）的发起时刻。
    last_encode: Instant,
    /// 当前复送窗口内已经成功产出码流的复送帧数。
    repeat_output_counter: u32,
    /// 当前复送窗口允许的最大复送帧数；新帧到达时重置为 `repeat_limit_cap`。
    repeat_output_limit: u32,
    /// 当前编码器对应的复送上限；换编码器后由 `set_repeat_limit` 更新。
    repeat_limit_cap: u32,
    /// 当前复送窗口内「编码成功但没有码流输出」的累计次数。
    repeat_no_outputs: u32,
    /// 连续编码失败次数；成功产出码流后清零。
    repeat_failures: u32,
    /// 是否已经有过一次成功的真实帧编码；未就绪时一律不复送。
    source_ready: bool,
}

impl StaticRefreshPacer {
    /// 创建节拍器：所有窗口计数归零，编码基准取当前时刻。
    pub fn new() -> Self {
        Self::with_repeat_limit(H264_REPEAT_LIMIT)
    }

    /// 按编码后端创建节拍器：AMD/AMF 传 [`AMF_REPEAT_LIMIT`]，其余传
    /// [`H264_REPEAT_LIMIT`]。上限只影响单个复送窗口的额度，不影响
    /// 30 fps 的频率门控。
    pub fn with_repeat_limit(repeat_limit: u32) -> Self {
        Self {
            last_encode: Instant::now(),
            repeat_output_counter: 0,
            repeat_output_limit: repeat_limit,
            repeat_limit_cap: repeat_limit,
            repeat_no_outputs: 0,
            repeat_failures: 0,
            source_ready: false,
        }
    }

    /// 真实新帧到达：清零复送窗口，等待这一帧真正编码成功后再复送。
    ///
    /// 与 rustdesk `on_frame` 一致：不清 `repeat_failures`，连续失败的
    /// 熔断状态要等一次成功编码才会解除。
    pub fn on_new_frame(&mut self) {
        self.repeat_output_counter = 0;
        self.repeat_output_limit = self.repeat_limit_cap;
        self.repeat_no_outputs = 0;
        self.source_ready = false;
    }

    /// 真实帧编码尝试结束。
    ///
    /// `success` 为 `true` 表示这一拍拿到的码流段数大于 0，编码器已经
    /// 建立了可复用的参考帧；`false` 表示编码成功但被驱动跳过（无输出）。
    /// 两种情况都刷新 `last_encode`，与 rustdesk 一致，避免编码耗时
    /// 被算进下一拍间隔。
    pub fn on_frame_encoded(&mut self, now: Instant, success: bool) {
        self.last_encode = now;
        if success {
            self.source_ready = true;
            self.repeat_failures = 0;
        }
    }

    /// 复送帧成功产出码流：累计一次，并解除失败计数。
    pub fn on_repeat_output(&mut self, now: Instant) {
        self.last_encode = now;
        self.repeat_output_counter = self.repeat_output_counter.saturating_add(1);
        self.repeat_failures = 0;
    }

    /// 复送帧被编码器接受但没有产出码流（AMD VCE 跳过重复画面）。
    pub fn on_repeat_no_output(&mut self, now: Instant) {
        self.last_encode = now;
        self.repeat_no_outputs = self.repeat_no_outputs.saturating_add(1);
    }

    /// 复送帧提交失败：同时累计「无输出」与「连续失败」。
    pub fn on_repeat_failure(&mut self, now: Instant) {
        self.last_encode = now;
        self.repeat_no_outputs = self.repeat_no_outputs.saturating_add(1);
        self.repeat_failures = self.repeat_failures.saturating_add(1);
    }

    /// 判断此刻是否该复送上一帧；返回 `true` 时同时把 `last_encode`
    /// 推进到 `now`，防止同一拍重复放行。
    ///
    /// `frame_interval` 是主循环当前的目标帧间隔；内部先夹到
    /// 1/30 秒的下限。门控顺序与 rustdesk `try_encode` 一致：
    /// 源未就绪 → 连续失败 → 连续无输出 → 复送额度 → 时间间隔。
    pub fn should_repeat(&mut self, now: Instant, frame_interval: Duration) -> bool {
        // 复送频率不超过 30 fps：目标帧间隔小于 1/30 秒时抬到下限。
        let frame_interval = frame_interval.max(Duration::from_secs(1) / MAX_REPEAT_FPS);
        if !self.source_ready {
            return false;
        }
        if self.repeat_failures >= MAX_REPEAT_FAILURES {
            return false;
        }
        if self.repeat_no_outputs >= MAX_REPEAT_NO_OUTPUTS {
            return false;
        }
        if self.repeat_output_counter >= self.repeat_output_limit {
            return false;
        }
        // 窗口内第一次补送（且还没有无输出记录）至少等 100 ms；
        // 之后按目标帧间隔推进。
        let interval = if self.repeat_output_counter == 0 && self.repeat_no_outputs == 0 {
            Duration::from_millis(INITIAL_REPEAT_INTERVAL_MS).max(frame_interval)
        } else {
            frame_interval
        };
        if now.duration_since(self.last_encode) < interval {
            return false;
        }
        self.last_encode = now;
        true
    }

    /// 清空全部状态；会话恢复重建编码器后调用。
    ///
    /// 保留已配置的复送上限：重建后上限要跟着新编码器走，不能退回默认档。
    pub fn reset(&mut self) {
        *self = Self::with_repeat_limit(self.repeat_limit_cap);
    }

    /// 更新当前编码器对应的复送上限。
    ///
    /// 只改上限不碰窗口计数：调用方必须在换编码器后紧跟一次 [`Self::reset`]，
    /// 否则旧窗口的计数会按新上限继续累积。
    pub fn set_repeat_limit(&mut self, repeat_limit: u32) {
        self.repeat_limit_cap = repeat_limit;
    }

    /// 当前复送窗口内成功产出码流的帧数。
    pub fn repeat_outputs(&self) -> u32 {
        self.repeat_output_counter
    }

    /// 当前复送窗口的帧数上限。
    pub fn repeat_limit(&self) -> u32 {
        self.repeat_output_limit
    }

    /// 当前编码器配置的复送上限（窗口重置后仍然是这个值）。
    pub fn repeat_limit_cap(&self) -> u32 {
        self.repeat_limit_cap
    }
}

impl Default for StaticRefreshPacer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 常用目标帧间隔：40 ms，能体现「按 spf 推进」又不受 33.3 ms 下限干扰。
    const SPF_40MS: Duration = Duration::from_millis(40);

    /// 构造一个已经完成首帧编码、可以开始复送的节拍器。
    fn ready_pacer(start: Instant) -> StaticRefreshPacer {
        let mut pacer = StaticRefreshPacer::new();
        pacer.on_new_frame();
        pacer.on_frame_encoded(start, true);
        pacer
    }

    #[test]
    fn does_not_repeat_before_source_is_ready() {
        let mut pacer = StaticRefreshPacer::new();
        let start = Instant::now();
        // 首帧还没编码成功，等再久也不允许复送。
        assert!(!pacer.should_repeat(start + Duration::from_secs(1), SPF_40MS));
    }

    #[test]
    fn first_repeat_waits_initial_interval() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        assert!(!pacer.should_repeat(start + Duration::from_millis(99), SPF_40MS));
        assert!(pacer.should_repeat(start + Duration::from_millis(100), SPF_40MS));
    }

    #[test]
    fn subsequent_repeats_follow_frame_interval() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let first = start + Duration::from_millis(100);
        assert!(pacer.should_repeat(first, SPF_40MS));
        pacer.on_repeat_output(first);
        // 第二次从第一次实际编码时刻起算 40 ms。
        assert!(!pacer.should_repeat(first + Duration::from_millis(39), SPF_40MS));
        assert!(pacer.should_repeat(first + Duration::from_millis(40), SPF_40MS));
    }

    #[test]
    fn repeat_interval_is_floored_at_max_repeat_fps() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let first = start + Duration::from_millis(100);
        // 目标帧间隔为 0 时按 1/30 秒处理（33.333 ms）。
        assert!(pacer.should_repeat(first, Duration::ZERO));
        pacer.on_repeat_output(first);
        assert!(!pacer.should_repeat(first + Duration::from_micros(33_333), Duration::ZERO));
        assert!(pacer.should_repeat(first + Duration::from_micros(33_334), Duration::ZERO));
    }

    #[test]
    fn stops_after_repeat_limit() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let mut now = start;
        for index in 0..H264_REPEAT_LIMIT {
            now += if index == 0 { Duration::from_millis(100) } else { SPF_40MS };
            assert!(pacer.should_repeat(now, SPF_40MS), "第 {index} 次复送应放行");
            pacer.on_repeat_output(now);
        }
        assert_eq!(pacer.repeat_outputs(), H264_REPEAT_LIMIT);
        // 额度用尽后，即使等足一个帧间隔也不再复送。
        assert!(!pacer.should_repeat(now + SPF_40MS, SPF_40MS));
    }

    #[test]
    fn stops_after_no_output_limit() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let mut now = start;
        for index in 0..MAX_REPEAT_NO_OUTPUTS {
            now += if index == 0 { Duration::from_millis(100) } else { SPF_40MS };
            assert!(pacer.should_repeat(now, SPF_40MS), "第 {index} 次无输出应放行");
            pacer.on_repeat_no_output(now);
        }
        assert!(!pacer.should_repeat(now + SPF_40MS, SPF_40MS));
    }

    #[test]
    fn stops_after_failure_limit() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let mut now = start;
        for index in 0..MAX_REPEAT_FAILURES {
            now += if index == 0 { Duration::from_millis(100) } else { SPF_40MS };
            assert!(pacer.should_repeat(now, SPF_40MS), "第 {index} 次失败应放行");
            pacer.on_repeat_failure(now);
        }
        // 连续 3 次失败后熔断，等真实新帧重置。
        assert!(!pacer.should_repeat(now + SPF_40MS, SPF_40MS));
    }

    #[test]
    fn new_frame_reopens_repeat_window() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let mut now = start;
        for _ in 0..H264_REPEAT_LIMIT {
            now += Duration::from_millis(100);
            assert!(pacer.should_repeat(now, SPF_40MS));
            pacer.on_repeat_output(now);
        }
        assert!(!pacer.should_repeat(now + SPF_40MS, SPF_40MS));
        // 新画面到达：窗口清零，下一次复送重新等 100 ms。
        now += Duration::from_millis(10);
        pacer.on_new_frame();
        pacer.on_frame_encoded(now, true);
        assert!(!pacer.should_repeat(now + Duration::from_millis(99), SPF_40MS));
        assert!(pacer.should_repeat(now + Duration::from_millis(100), SPF_40MS));
    }

    #[test]
    fn reset_clears_window() {
        let start = Instant::now();
        let mut pacer = ready_pacer(start);
        let first = start + Duration::from_millis(100);
        assert!(pacer.should_repeat(first, SPF_40MS));
        pacer.on_repeat_output(first);
        pacer.reset();
        // 重置后源未就绪，即使等很久也不复送。
        assert!(!pacer.should_repeat(first + Duration::from_secs(5), SPF_40MS));
        // 新帧重新编码成功后恢复，首次仍等 100 ms。
        let next = first + Duration::from_secs(6);
        pacer.on_new_frame();
        pacer.on_frame_encoded(next, true);
        assert!(pacer.should_repeat(next + Duration::from_millis(100), SPF_40MS));
    }

    /// 默认档仍是 H.264 的 60 帧。
    #[test]
    fn default_repeat_limit_is_h264_tier() {
        assert_eq!(StaticRefreshPacer::new().repeat_limit_cap(), H264_REPEAT_LIMIT);
        assert_eq!(StaticRefreshPacer::new().repeat_limit(), H264_REPEAT_LIMIT);
    }

    /// 按后端传入 AMF 上限后，窗口与上限都必须跟着变。
    #[test]
    fn with_repeat_limit_uses_amf_tier() {
        let pacer = StaticRefreshPacer::with_repeat_limit(AMF_REPEAT_LIMIT);
        assert_eq!(pacer.repeat_limit_cap(), AMF_REPEAT_LIMIT);
        assert_eq!(pacer.repeat_limit(), AMF_REPEAT_LIMIT);
    }

    /// 新帧只清零窗口计数，不能把 AMD 的 170 档退回 60。
    #[test]
    fn new_frame_keeps_configured_repeat_limit() {
        let start = Instant::now();
        let mut pacer = StaticRefreshPacer::with_repeat_limit(AMF_REPEAT_LIMIT);
        pacer.on_new_frame();
        pacer.on_frame_encoded(start, true);
        assert_eq!(pacer.repeat_limit(), AMF_REPEAT_LIMIT);
        // 复送满 60 帧后仍在窗口内，证明上限没有退回 H.264 档。
        let mut now = start;
        for index in 0..H264_REPEAT_LIMIT {
            now += if index == 0 { Duration::from_millis(100) } else { SPF_40MS };
            assert!(pacer.should_repeat(now, SPF_40MS), "第 {index} 次复送应放行");
            pacer.on_repeat_no_output(now);
        }
        assert_eq!(pacer.repeat_limit(), AMF_REPEAT_LIMIT);
    }

    /// AMF 档要跑到第 170 帧才停。
    #[test]
    fn amf_tier_stops_after_170_repeats() {
        let start = Instant::now();
        let mut pacer = StaticRefreshPacer::with_repeat_limit(AMF_REPEAT_LIMIT);
        pacer.on_new_frame();
        pacer.on_frame_encoded(start, true);
        let mut now = start;
        for index in 0..AMF_REPEAT_LIMIT {
            now += if index == 0 { Duration::from_millis(100) } else { SPF_40MS };
            assert!(pacer.should_repeat(now, SPF_40MS), "第 {index} 次复送应放行");
            pacer.on_repeat_output(now);
        }
        assert_eq!(pacer.repeat_outputs(), AMF_REPEAT_LIMIT);
        assert!(!pacer.should_repeat(now + SPF_40MS, SPF_40MS));
    }

    /// reset 必须保留调用方设定的上限，只清窗口计数与就绪位。
    #[test]
    fn reset_preserves_configured_repeat_limit() {
        let mut pacer = StaticRefreshPacer::with_repeat_limit(AMF_REPEAT_LIMIT);
        pacer.reset();
        assert_eq!(pacer.repeat_limit_cap(), AMF_REPEAT_LIMIT);
        assert_eq!(pacer.repeat_limit(), AMF_REPEAT_LIMIT);
        assert_eq!(pacer.repeat_outputs(), 0);
        assert!(!pacer.should_repeat(Instant::now() + Duration::from_secs(5), SPF_40MS));
    }

    /// set_repeat_limit 只改上限；随后 reset 才会把窗口额度刷成新档。
    #[test]
    fn set_repeat_limit_then_reset_applies_new_tier() {
        let mut pacer = StaticRefreshPacer::with_repeat_limit(H264_REPEAT_LIMIT);
        pacer.set_repeat_limit(AMF_REPEAT_LIMIT);
        assert_eq!(pacer.repeat_limit_cap(), AMF_REPEAT_LIMIT);
        assert_eq!(pacer.repeat_limit(), H264_REPEAT_LIMIT);
        pacer.reset();
        assert_eq!(pacer.repeat_limit(), AMF_REPEAT_LIMIT);
    }
}
