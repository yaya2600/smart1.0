//! 实时屏幕流的分片重组（S2 / T3）。
//!
//! 发送端把一个编码帧拆成多片，每片各自带 26 字节帧头。本模块把同一
//! `frame_seq` 的分片拼回一个完整码流，交给解码器。设计约束：
//!
//! - 单分片帧直接透传，不进入缓冲；
//! - 分片允许乱序到达（受 500 ms 组装窗口约束），但输出前必须集齐
//!   `0..fragment_total` 的全部下标；
//! - 视频宁可丢帧，不做帧内重传：缺片超过超时时间就丢弃整帧；
//! - 陈旧 `frame_seq` 直接忽略，避免旧帧分片污染新帧；
//! - 同一 `frame_seq` 的 `fragment_total` 或帧级元数据变化时整帧丢弃并报错。
//!
//! 超时判定完全由调用方传入的 `now_us` 驱动，不读系统时钟，便于无头单测。

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use thiserror::Error;
use tracing::debug;

use super::screen_stream::{ScreenFrame, ScreenFrameFlags};

/// 默认缺片超时，单位微秒。
///
/// 500 ms 与 `docs/SCREEN-STREAM-PROTOCOL.md` §7 T3.5 一致：实时屏幕宁可丢掉
/// 一个坏帧，也不愿为了等最后一片把整条画面延迟拖到 1 秒以上。
pub const SCREEN_REASSEMBLY_TIMEOUT_US: u64 = 500_000;

/// 合法分片总数下界：一帧至少有一个分片。
const MIN_FRAGMENT_TOTAL: u16 = 1;

/// 重组完成后输出的分片下标。完整帧不再分片，固定为 0。
const OUTPUT_FRAGMENT_INDEX: u16 = 0;

/// 重组完成后输出的分片总数。完整帧不再分片，固定为 1。
const OUTPUT_FRAGMENT_TOTAL: u16 = 1;

/// 一次 `feed` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenReassemblyOutcome {
    /// 本次分片凑齐了一整帧，负载是完整 H.264 码流。
    Completed(ScreenFrame),
    /// 还需要更多分片。
    Pending {
        /// 当前已收到的分片数。
        received: u16,
        /// 本帧总分片数。
        total: u16,
    },
    /// 分片属于陈旧帧，已忽略；调用方无需处理。
    Ignored,
}

/// 分片重组错误。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScreenReassemblyError {
    /// 分片总数为 0，无法表达一帧。
    #[error("屏幕帧 {frame_seq} 的 fragment_total 必须 >= 1，实际为 0")]
    ZeroFragmentTotal {
        /// 出错的帧序号。
        frame_seq: u32,
    },
    /// 分片下标必须小于总数。
    #[error("屏幕帧 {frame_seq} 分片下标越界：index={index}, total={total}")]
    FragmentIndexOutOfRange {
        /// 出错的帧序号。
        frame_seq: u32,
        /// 分片下标。
        index: u16,
        /// 分片总数。
        total: u16,
    },
    /// 同一帧的分片总数前后不一致，不能混组。
    #[error("屏幕帧 {frame_seq} 分片总数变化：原为 {expected}，新为 {actual}")]
    FragmentTotalChanged {
        /// 出错的帧序号。
        frame_seq: u32,
        /// 首个分片声明的总数。
        expected: u16,
        /// 后续分片声明的总数。
        actual: u16,
    },
    /// 同一帧的帧级元数据前后不一致，不能混组。
    #[error("屏幕帧 {frame_seq} 的 {field} 前后不一致")]
    FragmentMetadataChanged {
        /// 出错的帧序号。
        frame_seq: u32,
        /// 发生变化的字段名。
        field: &'static str,
    },
}

/// 正在组装的一帧。
#[derive(Debug)]
struct AssemblingFrame {
    /// 帧序号，同一帧所有分片必须相同。
    frame_seq: u32,
    /// 采集时刻，单位微秒；同一帧所有分片必须相同。
    capture_ts_us: u64,
    /// 帧标志位；同一帧所有分片必须相同。
    flags: ScreenFrameFlags,
    /// 本帧总分片数。
    fragment_total: u16,
    /// 首个分片到达时刻，单位微秒，用于超时判定。
    started_at_us: u64,
    /// 已收到的分片，按分片下标排序。
    fragments: BTreeMap<u16, Vec<u8>>,
}

impl AssemblingFrame {
    /// 用首个到达的分片建立组装状态。
    fn new(frame: &ScreenFrame, now_us: u64) -> Self {
        Self {
            frame_seq: frame.frame_seq,
            capture_ts_us: frame.capture_ts_us,
            flags: frame.flags,
            fragment_total: frame.fragment_total,
            started_at_us: now_us,
            fragments: BTreeMap::new(),
        }
    }

    /// 把已集齐的分片按 `0..fragment_total` 顺序拼成完整帧。
    ///
    /// `BTreeMap` 的迭代顺序就是分片下标升序，因此不需要额外排序。
    fn into_completed(self) -> ScreenFrame {
        let Self { frame_seq, capture_ts_us, flags, fragments, .. } = self;
        let mut payload = Vec::new();
        for (_, fragment) in fragments {
            payload.extend_from_slice(&fragment);
        }
        ScreenFrame {
            frame_seq,
            capture_ts_us,
            flags,
            fragment_index: OUTPUT_FRAGMENT_INDEX,
            fragment_total: OUTPUT_FRAGMENT_TOTAL,
            payload,
        }
    }
}

/// 屏幕帧分片重组器，单线程使用。
#[derive(Debug)]
pub struct ScreenFrameReassembler {
    /// 缺片超时，单位微秒。
    timeout_us: u64,
    /// 当前正在组装的帧；没有则为 `None`。
    active: Option<AssemblingFrame>,
    /// 已见过的最大帧序号，用于拒绝陈旧分片。
    highest_seq_seen: Option<u32>,
    /// 累计丢弃的未完成帧数。
    dropped_frames: u64,
    /// 累计忽略的重复分片数。
    duplicate_fragments: u64,
    /// 累计忽略的陈旧分片数。
    stale_fragments: u64,
}

impl Default for ScreenFrameReassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenFrameReassembler {
    /// 使用默认 500 ms 超时创建重组器。
    pub fn new() -> Self {
        Self::with_timeout(SCREEN_REASSEMBLY_TIMEOUT_US)
    }

    /// 使用指定超时创建重组器，单位微秒。
    ///
    /// 生产路径用 `new()`；测试或后续 UDP 通道可传更短/更长窗口。
    pub fn with_timeout(timeout_us: u64) -> Self {
        Self {
            timeout_us,
            active: None,
            highest_seq_seen: None,
            dropped_frames: 0,
            duplicate_fragments: 0,
            stale_fragments: 0,
        }
    }

    /// 清空当前重组状态，为新一条屏幕流会话重新计数。
    ///
    /// 2590 的 stop/start 会让 agent 重建推流器，`frame_seq` 从 0 重新开始。
    /// 如果保留 `highest_seq_seen`，新流的每一帧都会被 `is_stale()` 判成陈旧
    /// 数据而丢弃，表现为「停止后再启动，前端帧数不再增长」。
    ///
    /// 只清会话状态与诊断计数；超时参数和调用方持有的订阅句柄不受影响。
    pub fn reset(&mut self) {
        self.active = None;
        self.highest_seq_seen = None;
        self.dropped_frames = 0;
        self.duplicate_fragments = 0;
        self.stale_fragments = 0;
    }

    /// 喂入一个分片。
    ///
    /// `now_us` 是调用方的单调时钟读数，单位微秒；只用于缺片超时。
    /// 返回 `Completed` 表示本次凑齐了整帧，返回 `Pending` 表示继续等。
    pub fn feed(
        &mut self,
        frame: ScreenFrame,
        now_us: u64,
    ) -> Result<ScreenReassemblyOutcome, ScreenReassemblyError> {
        self.expire(now_us);

        if frame.fragment_total < MIN_FRAGMENT_TOTAL {
            return Err(ScreenReassemblyError::ZeroFragmentTotal { frame_seq: frame.frame_seq });
        }
        if frame.fragment_index >= frame.fragment_total {
            return Err(ScreenReassemblyError::FragmentIndexOutOfRange {
                frame_seq: frame.frame_seq,
                index: frame.fragment_index,
                total: frame.fragment_total,
            });
        }

        if self.is_stale(frame.frame_seq) {
            self.stale_fragments += 1;
            return Ok(ScreenReassemblyOutcome::Ignored);
        }

        // 新帧打断旧帧：旧帧未收齐，按丢帧处理，然后开始新帧。
        // 先只读地判断是否需要打断，避免与 take() 的可变借用冲突。
        let interrupts_active =
            self.active.as_ref().is_some_and(|active| frame.frame_seq > active.frame_seq);
        if interrupts_active && let Some(dropped) = self.active.take() {
            self.abandon(dropped, "new_frame");
        }

        // 同一帧继续组装；否则用当前分片新建组装状态。
        // 单分片帧在没有同序号未完成帧时直接透传，不占组装缓冲。
        let mut active = match self.active.take() {
            Some(active) => active,
            None => {
                self.highest_seq_seen = Some(frame.frame_seq);
                if frame.fragment_total == OUTPUT_FRAGMENT_TOTAL {
                    return Ok(ScreenReassemblyOutcome::Completed(frame));
                }
                AssemblingFrame::new(&frame, now_us)
            }
        };

        if active.fragment_total != frame.fragment_total {
            let expected = active.fragment_total;
            let actual = frame.fragment_total;
            let frame_seq = active.frame_seq;
            self.abandon(active, "fragment_total_changed");
            return Err(ScreenReassemblyError::FragmentTotalChanged {
                frame_seq,
                expected,
                actual,
            });
        }
        if active.capture_ts_us != frame.capture_ts_us {
            let frame_seq = active.frame_seq;
            self.abandon(active, "capture_ts_changed");
            return Err(ScreenReassemblyError::FragmentMetadataChanged {
                frame_seq,
                field: "capture_ts_us",
            });
        }
        if active.flags != frame.flags {
            let frame_seq = active.frame_seq;
            self.abandon(active, "flags_changed");
            return Err(ScreenReassemblyError::FragmentMetadataChanged {
                frame_seq,
                field: "flags",
            });
        }

        // 重复分片不重复追加；保留先到的一份，计数用于诊断。
        match active.fragments.entry(frame.fragment_index) {
            Entry::Occupied(_) => {
                self.duplicate_fragments += 1;
            }
            Entry::Vacant(slot) => {
                slot.insert(frame.payload);
            }
        }

        // 分片下标都经过范围校验，且不允许重复，因此「数量等于总数」
        // 就等价于 `0..fragment_total` 全齐。
        if active.fragments.len() == usize::from(active.fragment_total) {
            let completed = active.into_completed();
            self.highest_seq_seen = Some(completed.frame_seq);
            return Ok(ScreenReassemblyOutcome::Completed(completed));
        }

        let received = active.fragments.len() as u16;
        let total = active.fragment_total;
        self.active = Some(active);
        Ok(ScreenReassemblyOutcome::Pending { received, total })
    }

    /// 检查并丢弃超时未集齐的帧。
    ///
    /// 返回 `true` 表示本次确实丢弃了一帧。调用方可以周期性调用，也可以在
    /// 每次 `feed` 前依赖内部自动调用。
    pub fn expire(&mut self, now_us: u64) -> bool {
        let expired = match self.active.as_ref() {
            Some(active) => now_us.saturating_sub(active.started_at_us) >= self.timeout_us,
            None => false,
        };
        if !expired {
            return false;
        }
        if let Some(active) = self.active.take() {
            self.abandon(active, "timeout");
        }
        true
    }

    /// 累计丢弃的未完成帧数。
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// 累计忽略的重复分片数。
    pub fn duplicate_fragments(&self) -> u64 {
        self.duplicate_fragments
    }

    /// 累计忽略的陈旧分片数。
    pub fn stale_fragments(&self) -> u64 {
        self.stale_fragments
    }

    /// 判断分片是否属于已经完成或已经丢弃的旧帧。
    fn is_stale(&self, frame_seq: u32) -> bool {
        let Some(highest) = self.highest_seq_seen else {
            return false;
        };
        if frame_seq < highest {
            return true;
        }
        if frame_seq > highest {
            return false;
        }
        // 序号相同：只有正在组装的那一帧可以继续收片，否则是完成/丢弃后的迟到分片。
        match self.active.as_ref() {
            Some(active) => active.frame_seq != frame_seq,
            None => true,
        }
    }

    /// 丢弃一个未完成帧并计数。
    fn abandon(&mut self, active: AssemblingFrame, reason: &'static str) {
        self.dropped_frames += 1;
        debug!(
            frame_seq = active.frame_seq,
            received = active.fragments.len(),
            total = active.fragment_total,
            reason,
            "屏幕帧未集齐，整帧丢弃"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个分片。帧级字段在同一帧的所有分片里保持一致。
    fn fragment(frame_seq: u32, index: u16, total: u16, payload: &[u8]) -> ScreenFrame {
        ScreenFrame {
            frame_seq,
            capture_ts_us: 1_000,
            flags: ScreenFrameFlags::keyframe(),
            fragment_index: index,
            fragment_total: total,
            payload: payload.to_vec(),
        }
    }

    // ── T3.1 单分片帧立即产出 ──────────────────────────────────────────────

    #[test]
    fn t3_1_single_fragment_completes_immediately() {
        let mut reassembler = ScreenFrameReassembler::new();
        let outcome = reassembler.feed(fragment(1, 0, 1, b"single"), 0).expect("feed");

        match outcome {
            ScreenReassemblyOutcome::Completed(frame) => {
                assert_eq!(frame.frame_seq, 1);
                assert_eq!(frame.payload, b"single");
                assert_eq!(frame.fragment_index, 0);
                assert_eq!(frame.fragment_total, 1);
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }
        assert_eq!(reassembler.dropped_frames(), 0);
    }

    // ── T3.8 stop/start 后序号从 0 重新开始 ──────────────────────────────

    #[test]
    fn t3_8_reset_accepts_new_stream_starting_at_zero() {
        let mut reassembler = ScreenFrameReassembler::new();
        let old = reassembler.feed(fragment(3000, 0, 1, b"old-stream"), 0).expect("feed old");
        assert!(matches!(old, ScreenReassemblyOutcome::Completed(_)));

        // 未复位时，新流的 0 号帧会被当成上一轮的陈旧帧。
        let stale = reassembler.feed(fragment(0, 0, 1, b"new-stream"), 10).expect("feed new");
        assert_eq!(stale, ScreenReassemblyOutcome::Ignored);

        reassembler.reset();
        let fresh = reassembler.feed(fragment(0, 0, 1, b"new-stream"), 20).expect("feed new");
        match fresh {
            ScreenReassemblyOutcome::Completed(frame) => {
                assert_eq!(frame.frame_seq, 0);
                assert_eq!(frame.payload, b"new-stream");
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }
        assert_eq!(reassembler.stale_fragments(), 0);
    }

    // ── T3.2 两片按序到达 ──────────────────────────────────────────────────

    #[test]
    fn t3_2_two_fragments_in_order() {
        let mut reassembler = ScreenFrameReassembler::new();
        let first = reassembler.feed(fragment(2, 0, 2, b"hello "), 0).expect("feed 0");
        assert_eq!(first, ScreenReassemblyOutcome::Pending { received: 1, total: 2 });

        let second = reassembler.feed(fragment(2, 1, 2, b"world"), 10).expect("feed 1");
        match second {
            ScreenReassemblyOutcome::Completed(frame) => {
                assert_eq!(frame.payload, b"hello world");
                assert_eq!(frame.frame_seq, 2);
                assert!(frame.flags.is_keyframe());
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }
    }

    // ── T3.3 两片乱序到达（1 后 0） ────────────────────────────────────────

    #[test]
    fn t3_3_two_fragments_out_of_order() {
        let mut reassembler = ScreenFrameReassembler::new();
        let first = reassembler.feed(fragment(3, 1, 2, b"second"), 0).expect("feed 1");
        assert_eq!(first, ScreenReassemblyOutcome::Pending { received: 1, total: 2 });

        let second = reassembler.feed(fragment(3, 0, 2, b"first-"), 10).expect("feed 0");
        match second {
            ScreenReassemblyOutcome::Completed(frame) => {
                assert_eq!(frame.payload, b"first-second");
                assert_eq!(frame.frame_seq, 3);
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }
    }

    // ── T3.4 重复分片不重复追加 ────────────────────────────────────────────

    #[test]
    fn t3_4_duplicate_fragment_is_ignored_and_counted() {
        let mut reassembler = ScreenFrameReassembler::new();
        reassembler.feed(fragment(4, 0, 2, b"left"), 0).expect("feed 0");
        let duplicate = reassembler.feed(fragment(4, 0, 2, b"left"), 10).expect("feed dup");
        assert_eq!(duplicate, ScreenReassemblyOutcome::Pending { received: 1, total: 2 });
        assert_eq!(reassembler.duplicate_fragments(), 1);

        let completed = reassembler.feed(fragment(4, 1, 2, b"right"), 20).expect("feed 1");
        match completed {
            ScreenReassemblyOutcome::Completed(frame) => assert_eq!(frame.payload, b"leftright"),
            other => panic!("期望 Completed，实际 {other:?}"),
        }
        assert_eq!(reassembler.dropped_frames(), 0);
    }

    // ── T3.5 缺片超时丢弃整帧 ──────────────────────────────────────────────

    #[test]
    fn t3_5_missing_fragment_times_out() {
        let mut reassembler = ScreenFrameReassembler::new();
        reassembler.feed(fragment(5, 0, 3, b"a"), 1_000).expect("feed 0");
        reassembler.feed(fragment(5, 2, 3, b"c"), 1_100).expect("feed 2");

        assert!(!reassembler.expire(1_000 + SCREEN_REASSEMBLY_TIMEOUT_US - 1));
        assert_eq!(reassembler.dropped_frames(), 0);

        assert!(reassembler.expire(1_000 + SCREEN_REASSEMBLY_TIMEOUT_US));
        assert_eq!(reassembler.dropped_frames(), 1);

        // 超时后同一帧的迟到分片属于陈旧数据，不能再开新组装。
        let late = reassembler.feed(fragment(5, 1, 3, b"b"), 1_000 + SCREEN_REASSEMBLY_TIMEOUT_US);
        assert_eq!(late.expect("feed late"), ScreenReassemblyOutcome::Ignored);
        assert_eq!(reassembler.stale_fragments(), 1);
    }

    // ── T3.6 新帧打断未完成旧帧 ────────────────────────────────────────────

    #[test]
    fn t3_6_new_frame_interrupts_incomplete_frame() {
        let mut reassembler = ScreenFrameReassembler::new();
        reassembler.feed(fragment(6, 0, 2, b"old"), 0).expect("feed old");

        let new_frame = reassembler.feed(fragment(7, 0, 2, b"new-"), 10).expect("feed new");
        assert_eq!(new_frame, ScreenReassemblyOutcome::Pending { received: 1, total: 2 });
        assert_eq!(reassembler.dropped_frames(), 1);

        let completed = reassembler.feed(fragment(7, 1, 2, b"frame"), 20).expect("feed new 1");
        match completed {
            ScreenReassemblyOutcome::Completed(frame) => {
                assert_eq!(frame.frame_seq, 7);
                assert_eq!(frame.payload, b"new-frame");
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }

        // 旧帧迟到分片不得污染新帧。
        let late = reassembler.feed(fragment(6, 1, 2, b"late"), 30).expect("feed late");
        assert_eq!(late, ScreenReassemblyOutcome::Ignored);
    }

    // ── T3.7 补充：多片帧被同序号单分片覆盖 ────────────────────────────────

    #[test]
    fn t3_7_single_fragment_cannot_replace_incomplete_multi_fragment_frame() {
        let mut reassembler = ScreenFrameReassembler::new();
        reassembler.feed(fragment(10, 0, 2, b"a"), 0).expect("feed 0/2");

        let err = reassembler.feed(fragment(10, 0, 1, b"b"), 10).expect_err("应当报错");
        assert_eq!(
            err,
            ScreenReassemblyError::FragmentTotalChanged { frame_seq: 10, expected: 2, actual: 1 }
        );
        assert_eq!(reassembler.dropped_frames(), 1);
    }

    // ── T3.7 同一帧的 fragment_total 变化 ──────────────────────────────────

    #[test]
    fn t3_7_fragment_total_change_drops_and_reports_error() {
        let mut reassembler = ScreenFrameReassembler::new();
        reassembler.feed(fragment(8, 0, 2, b"a"), 0).expect("feed 0/2");

        let err = reassembler.feed(fragment(8, 1, 3, b"b"), 10).expect_err("应当报错");
        assert_eq!(
            err,
            ScreenReassemblyError::FragmentTotalChanged { frame_seq: 8, expected: 2, actual: 3 }
        );
        assert_eq!(reassembler.dropped_frames(), 1);

        // 同一序号不能再混组；新序号可以正常开始。
        let stale = reassembler.feed(fragment(8, 0, 3, b"x"), 20).expect("feed stale");
        assert_eq!(stale, ScreenReassemblyOutcome::Ignored);

        let next = reassembler.feed(fragment(9, 0, 1, b"next"), 30).expect("feed next");
        match next {
            ScreenReassemblyOutcome::Completed(frame) => {
                assert_eq!(frame.frame_seq, 9);
                assert_eq!(frame.payload, b"next");
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }
    }
}
