//! 屏幕帧发送队列（S3：背压模型）。
//!
//! 设计文档：`docs/SCREEN-STREAM-PROTOCOL.md` §4。实时屏幕流的核心取舍是
//! 「宁可丢帧，也不攒延迟」：队列只保留最近几帧，满了一律丢**最旧**的一帧，
//! 新帧照常入队。攒 10 帧按 30 fps 算就是 333 ms 延迟，画面会明显滞后于操作。
//!
//! 本模块只负责队列语义与计数，不涉及编码、传输和线程模型：
//! - agent 侧由编码线程 `push`、发送线程 `pop`；
//! - teamserver 侧由 2590 回调 `push`、WS 推送任务 `pop`（S8 复用同一实现）。
//!
//! **丢帧必须补关键帧，但不是每丢一帧补一个。** 队列只负责丢帧与计数，
//! 并在返回值里报告「这一帧是溢出丢弃的」；真正的请求由调用方交给
//! [`ScreenKeyframeThrottle`](super::screen_keyframe::ScreenKeyframeThrottle)
//! 节流（丢帧路径默认 250 ms 合并一次），本模块不读时钟、不产生请求。

use std::collections::VecDeque;
use std::fmt;

use super::screen_stream::ScreenFrame;

/// 默认队列容量，单位帧。
///
/// 2 = 「正在发送的一帧 + 排队的一帧」：轻微抖动（例如一次 GC 或一次磁盘
/// 阻塞）不会立刻丢帧；同时最多只多出 1 帧的延迟，符合实时优先的目标。
pub const SCREEN_FRAME_QUEUE_CAPACITY: usize = 2;

/// 队列最小容量，单位帧。
///
/// 容量 0 的队列无法存储任何帧，等价于「永远丢帧」，没有任何使用场景；
/// 构造时把非法值抬到 1，避免调用方拿到一个永远出不了帧的对象。
const MIN_QUEUE_CAPACITY: usize = 1;

/// 一次 `push` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenEnqueueOutcome {
    /// 队列未满，帧直接入队，没有丢弃任何旧帧。
    Enqueued,
    /// 队列已满：最旧的一帧被丢弃，新帧已入队。
    DroppedOldest {
        /// 被丢弃帧的序号，用于日志定位是哪一帧断了参考链。
        frame_seq: u32,
        /// 被丢弃帧是否为关键帧（IDR）。
        ///
        /// 关键帧被丢影响更大：接收端在下一次 IDR 之前完全无法解码，
        /// 日志里要能区分这种情况。
        was_keyframe: bool,
    },
}

impl ScreenEnqueueOutcome {
    /// 本次入队是否丢弃了旧帧。
    ///
    /// 返回 `true` 表示接收端的参考链已断，调用方必须走
    /// [`ScreenKeyframeCause::FrameLoss`](super::screen_keyframe::ScreenKeyframeCause::FrameLoss)
    /// 这条补帧路径；`false` 表示正常入队，不需要额外请求 IDR。
    pub fn dropped_frame(self) -> bool {
        matches!(self, Self::DroppedOldest { .. })
    }
}

/// 队列计数快照，供 INFO 日志每 5 秒汇总一次。
///
/// 全部是单调递增的累计值（`len` / `capacity` 除外），调用方自己做差值
/// 就能算出这一窗口的 fps 与丢帧率。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenFrameQueueStats {
    /// 队列容量，单位帧。
    pub capacity: usize,
    /// 当前排队帧数，单位帧。
    pub len: usize,
    /// 累计成功入队的帧数（含后来被溢出丢弃的帧）。
    pub pushed_frames: u64,
    /// 累计被 `pop` 取走并交给发送端的帧数。
    pub delivered_frames: u64,
    /// 累计丢弃帧数 = 溢出丢弃 + 无消费者时主动丢弃。
    pub dropped_frames: u64,
    /// 累计丢弃的关键帧数，是 `dropped_frames` 的子集。
    pub dropped_keyframes: u64,
}

/// 有界屏幕帧队列：容量固定，满时丢最旧。
///
/// 不实现 `Clone`：队列代表独占的待发送状态，复制一份会导致同一帧被发两次。
pub struct ScreenFrameQueue {
    /// 容量上限，单位帧，恒 >= 1。
    capacity: usize,
    /// 待发送帧，队首最旧、队尾最新。
    frames: VecDeque<ScreenFrame>,
    /// 累计入队帧数。
    pushed_frames: u64,
    /// 累计出队帧数。
    delivered_frames: u64,
    /// 累计丢弃帧数。
    dropped_frames: u64,
    /// 累计丢弃的关键帧数。
    dropped_keyframes: u64,
}

impl ScreenFrameQueue {
    /// 按默认容量（2 帧）创建队列。
    pub fn new() -> Self {
        Self::with_capacity(SCREEN_FRAME_QUEUE_CAPACITY)
    }

    /// 按指定容量创建队列；容量为 0 时抬到 1。
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(MIN_QUEUE_CAPACITY);
        Self {
            capacity,
            frames: VecDeque::with_capacity(capacity),
            pushed_frames: 0,
            delivered_frames: 0,
            dropped_frames: 0,
            dropped_keyframes: 0,
        }
    }

    /// 把一帧放入队尾；队列已满时先丢队首（最旧）再入队。
    ///
    /// 返回被丢弃帧的信息，调用方据此打日志与统计。**不会**自动请求关键帧：
    /// 返回 `DroppedOldest` 时，调用方必须立刻用当前单调时间调用
    /// `ScreenKeyframeThrottle::request(now_us, ScreenKeyframeCause::FrameLoss)`。
    /// 参考链已经断了，不补 IDR 就会一直花屏到下一次兜底（默认 5 秒）；
    /// 连续丢帧由节流器按 250 ms 合并，不需要调用方自己去重。
    pub fn push(&mut self, frame: ScreenFrame) -> ScreenEnqueueOutcome {
        self.pushed_frames = self.pushed_frames.saturating_add(1);

        if self.frames.len() >= self.capacity {
            // 容量恒 >= 1，这里必然能弹出一帧；用 if let 而不是 unwrap，
            // 保证未来容量语义变化时也不会 panic。
            if let Some(dropped) = self.frames.pop_front() {
                self.note_dropped_frame(&dropped);
                let outcome = ScreenEnqueueOutcome::DroppedOldest {
                    frame_seq: dropped.frame_seq,
                    was_keyframe: dropped.flags.is_keyframe(),
                };
                self.frames.push_back(frame);
                return outcome;
            }
        }

        self.frames.push_back(frame);
        ScreenEnqueueOutcome::Enqueued
    }

    /// 取出队首（最旧）的一帧；队列为空返回 `None`。
    pub fn pop(&mut self) -> Option<ScreenFrame> {
        let frame = self.frames.pop_front()?;
        self.delivered_frames = self.delivered_frames.saturating_add(1);
        Some(frame)
    }

    /// 丢弃一帧，但不入队。
    ///
    /// 用于「当前没有订阅者 / 屏幕流未开启」的场景：帧已经编码出来了，
    /// 直接扔掉并计数，避免无人观看时白白占内存。这类丢弃**不需要补 IDR**：
    /// 没有接收端，也就没有参考链要恢复。
    pub fn discard(&mut self, frame: &ScreenFrame) {
        self.note_dropped_frame(frame);
    }

    /// 当前排队帧数，单位帧。
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// 队列是否为空。
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// 队列容量，单位帧。
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 累计丢弃帧数。
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// 计数器快照。
    pub fn stats(&self) -> ScreenFrameQueueStats {
        ScreenFrameQueueStats {
            capacity: self.capacity,
            len: self.frames.len(),
            pushed_frames: self.pushed_frames,
            delivered_frames: self.delivered_frames,
            dropped_frames: self.dropped_frames,
            dropped_keyframes: self.dropped_keyframes,
        }
    }

    /// 记录一次丢弃：只做计数，不产生任何请求。
    fn note_dropped_frame(&mut self, frame: &ScreenFrame) {
        self.dropped_frames = self.dropped_frames.saturating_add(1);
        if frame.flags.is_keyframe() {
            self.dropped_keyframes = self.dropped_keyframes.saturating_add(1);
        }
    }
}

impl Default for ScreenFrameQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ScreenFrameQueue {
    /// 只打印计数，不打印帧负载：一帧关键帧可能有几百 KB，
    /// 直接 Debug 会污染日志。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenFrameQueue")
            .field("capacity", &self.capacity)
            .field("len", &self.frames.len())
            .field("pushed_frames", &self.pushed_frames)
            .field("delivered_frames", &self.delivered_frames)
            .field("dropped_frames", &self.dropped_frames)
            .field("dropped_keyframes", &self.dropped_keyframes)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demon::ScreenFrameFlags;

    /// 构造一帧固定内容的测试帧。
    fn frame(seq: u32, keyframe: bool) -> ScreenFrame {
        ScreenFrame {
            frame_seq: seq,
            capture_ts_us: u64::from(seq) * 1_000,
            flags: if keyframe {
                ScreenFrameFlags::keyframe()
            } else {
                ScreenFrameFlags::default()
            },
            fragment_index: 0,
            fragment_total: 1,
            payload: vec![seq as u8; 4],
        }
    }

    #[test]
    fn default_capacity_is_two() {
        let queue = ScreenFrameQueue::new();
        assert_eq!(queue.capacity(), SCREEN_FRAME_QUEUE_CAPACITY);
        assert_eq!(queue.capacity(), 2);
        assert!(queue.is_empty());
    }

    #[test]
    fn pushes_and_pops_in_fifo_order() {
        let mut queue = ScreenFrameQueue::new();
        assert_eq!(queue.push(frame(0, true)), ScreenEnqueueOutcome::Enqueued);
        assert_eq!(queue.push(frame(1, false)), ScreenEnqueueOutcome::Enqueued);
        assert_eq!(queue.len(), 2);

        assert_eq!(queue.pop().expect("first").frame_seq, 0);
        assert_eq!(queue.pop().expect("second").frame_seq, 1);
        assert!(queue.pop().is_none());

        let stats = queue.stats();
        assert_eq!(stats.pushed_frames, 2);
        assert_eq!(stats.delivered_frames, 2);
        assert_eq!(stats.dropped_frames, 0);
        assert_eq!(stats.len, 0);
    }

    #[test]
    fn full_queue_drops_oldest_and_keeps_newest() {
        let mut queue = ScreenFrameQueue::new();
        queue.push(frame(0, false));
        queue.push(frame(1, false));

        let outcome = queue.push(frame(2, false));
        assert_eq!(
            outcome,
            ScreenEnqueueOutcome::DroppedOldest { frame_seq: 0, was_keyframe: false }
        );

        assert_eq!(queue.pop().expect("newest-2").frame_seq, 1);
        assert_eq!(queue.pop().expect("newest-1").frame_seq, 2);
        assert!(queue.pop().is_none());
        assert_eq!(queue.dropped_frames(), 1);
    }

    #[test]
    fn pop_on_empty_queue_returns_none() {
        let mut queue = ScreenFrameQueue::new();
        assert!(queue.pop().is_none());
        assert_eq!(queue.stats().delivered_frames, 0);
    }

    #[test]
    fn capacity_zero_is_clamped_to_one() {
        let mut queue = ScreenFrameQueue::with_capacity(0);
        assert_eq!(queue.capacity(), 1);

        queue.push(frame(0, false));
        let outcome = queue.push(frame(1, false));
        assert_eq!(
            outcome,
            ScreenEnqueueOutcome::DroppedOldest { frame_seq: 0, was_keyframe: false }
        );
        assert_eq!(queue.pop().expect("remaining").frame_seq, 1);
    }

    #[test]
    fn consecutive_drops_are_counted() {
        let mut queue = ScreenFrameQueue::new();
        for seq in 0..10 {
            queue.push(frame(seq, false));
        }
        assert_eq!(queue.dropped_frames(), 8);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.pop().expect("second-last").frame_seq, 8);
        assert_eq!(queue.pop().expect("last").frame_seq, 9);

        let stats = queue.stats();
        assert_eq!(stats.pushed_frames, 10);
        assert_eq!(stats.delivered_frames, 2);
        assert_eq!(stats.dropped_frames, 8);
        // 入队 = 出队 + 丢弃 + 仍在队列，计数不能漏也不能重复。
        assert_eq!(
            stats.pushed_frames,
            stats.delivered_frames + stats.dropped_frames + stats.len as u64
        );
    }

    #[test]
    fn dropped_keyframe_is_counted_separately() {
        let mut queue = ScreenFrameQueue::new();
        queue.push(frame(0, true));
        queue.push(frame(1, false));

        let outcome = queue.push(frame(2, false));
        assert_eq!(
            outcome,
            ScreenEnqueueOutcome::DroppedOldest { frame_seq: 0, was_keyframe: true }
        );

        let stats = queue.stats();
        assert_eq!(stats.dropped_frames, 1);
        assert_eq!(stats.dropped_keyframes, 1);
    }

    #[test]
    fn discard_without_consumer_counts_frame() {
        let mut queue = ScreenFrameQueue::new();
        queue.discard(&frame(7, true));

        let stats = queue.stats();
        assert_eq!(stats.dropped_frames, 1);
        assert_eq!(stats.dropped_keyframes, 1);
        assert_eq!(stats.pushed_frames, 0);
        assert_eq!(stats.len, 0);
    }

    #[test]
    fn dropped_frame_helper_reports_reference_break() {
        let mut queue = ScreenFrameQueue::new();
        assert!(!ScreenEnqueueOutcome::Enqueued.dropped_frame(), "正常入队不需要补 IDR");

        queue.push(frame(0, false));
        queue.push(frame(1, false));
        let outcome = queue.push(frame(2, false));
        assert!(outcome.dropped_frame(), "溢出丢弃必须让调用方去补 IDR");
        assert_eq!(
            outcome,
            ScreenEnqueueOutcome::DroppedOldest { frame_seq: 0, was_keyframe: false }
        );
    }

    #[test]
    fn debug_output_does_not_include_payload() {
        let mut queue = ScreenFrameQueue::new();
        let mut big = frame(0, true);
        big.payload = vec![0xAB; 4096];
        queue.push(big);

        let text = format!("{queue:?}");
        assert!(text.contains("capacity"));
        assert!(text.contains("len"));
        assert!(!text.contains("payload"), "Debug 不应打印帧负载");
        assert!(text.len() < 512, "Debug 输出必须简短");
    }
}
