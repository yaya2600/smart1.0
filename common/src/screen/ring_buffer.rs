//! SmartLink 屏幕重传环形缓冲。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §4.4（NACK 兜底）。
//!
//! 用途：FEC 恢复不了的时候，接收端会发 NACK 点名要某几片；发送端必须
//! 还能把「刚刚发出去的那几帧」原样再发一次。存**已经加密好的整包**
//! 而不是明文：明文多留一份就多一份泄露面；重传时解开头、置重传标志
//! 后再按 Native Wire v3 重新加封。
//!
//! 容量取 8 帧 / 8 MiB：多 FEC 块大帧最大约 4.9 MiB，需要完整留在
//! 重传窗口里；8 帧 = 1080p30 下约 267 ms，刚好覆盖一个最坏 RTT（200 ms）
//! 的 NACK 来回。再大的缓冲对实时视频没有意义：补回来的帧早就错过解码时机。

use std::collections::VecDeque;

/// 环形缓冲最多保留多少帧。
///
/// 与 §4.4 的「发送端 8 帧 ring buffer」一致。
pub const SCREEN_RING_MAX_FRAMES: usize = 8;

/// 环形缓冲最多占多少字节。
///
/// 多 FEC 块大帧 16 块 × 255 片 × 约 1.2 KiB 约 4.9 MiB，预留 8 MiB
/// 让最大的单帧 IDR 完整留在重传窗口里，同时还能容纳紧随其后的若干 P 帧。
pub const SCREEN_RING_MAX_BYTES: usize = 8 * 1024 * 1024;

/// 单帧体积超过整个缓冲上限时直接拒绝，避免刚存进去就被自己淘汰。
///
/// 这一条同时挡住「对端伪造 frag_cnt=65535」造成的内存放大：合法大帧
/// 按多 FEC 块拆分后最多约 4.9 MiB，仍在 8 MiB 上限内。
pub const SCREEN_RING_MAX_FRAME_BYTES: usize = SCREEN_RING_MAX_BYTES;

/// 环形缓冲的拒绝原因。
///
/// 全部属于「调用方不该这么调」，不是网络错误：拿到错误应当记日志并丢弃
/// 本次写入，不要让 agent 主循环停下来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingError {
    /// 帧序号倒退或重复。
    ///
    /// 帧序号在会话内必须单调递增，否则重传时无法区分「新帧」与「旧帧」。
    NonMonotonic {
        /// 缓冲期望的下一个帧序号。
        expected: u32,
        /// 本次传入的帧序号。
        got: u32,
    },
    /// 单帧体积超过 [`SCREEN_RING_MAX_FRAME_BYTES`]。
    FrameTooLarge {
        /// 该帧所有数据报的字节总和。
        bytes: usize,
    },
}

impl std::fmt::Display for RingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonMonotonic { expected, got } => {
                write!(f, "frame_seq not monotonic: expected {expected}, got {got}")
            }
            Self::FrameTooLarge { bytes } => {
                write!(
                    f,
                    "frame too large for retransmit ring: {bytes} > {SCREEN_RING_MAX_FRAME_BYTES}"
                )
            }
        }
    }
}

impl std::error::Error for RingError {}

/// 环形缓冲里的一帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingFrame {
    /// 帧序号，与 UDP 头里的 `frame_seq` 一致。
    pub frame_seq: u32,
    /// 该帧的全部数据报（含 18 字节头），下标即 `frag_idx`。
    pub datagrams: Vec<Vec<u8>>,
    /// 该帧占用的字节总和，用于容量核算，避免每次重算。
    pub bytes: usize,
}

impl RingFrame {
    /// 取指定下标的整包数据；越界返回 `None`。
    pub fn datagram(&self, frag_idx: usize) -> Option<&[u8]> {
        self.datagrams.get(frag_idx).map(Vec::as_slice)
    }

    /// 该帧的数据报数量。
    pub fn fragment_count(&self) -> usize {
        self.datagrams.len()
    }
}

/// 8 帧定长环形缓冲。
///
/// 淘汰策略是 FIFO：视频是严格按时间推进的，最旧的帧最先过期，
/// 不需要 LRU 这类花活。
#[derive(Debug, Default)]
pub struct RetransmitRing {
    /// 从旧到新的帧队列。
    frames: VecDeque<RingFrame>,
    /// 当前占用字节数，与 `frames` 内 `bytes` 之和保持一致。
    bytes: usize,
    /// 已记录的最大帧序号 + 1；`None` 表示还没记录过任何帧。
    next_seq: Option<u32>,
}

impl RetransmitRing {
    /// 新建一个空缓冲。
    pub const fn new() -> Self {
        Self { frames: VecDeque::new(), bytes: 0, next_seq: None }
    }

    /// 记录一帧。
    ///
    /// 调用方必须按 `frame_seq` 递增顺序写入；重复写入同一帧会被拒绝，
    /// 因为重传只补缺失分片，不会整帧重写。
    pub fn record(&mut self, frame_seq: u32, datagrams: Vec<Vec<u8>>) -> Result<(), RingError> {
        if let Some(expected) = self.next_seq
            && frame_seq != expected
        {
            return Err(RingError::NonMonotonic { expected, got: frame_seq });
        }

        let bytes: usize = datagrams.iter().map(Vec::len).sum();
        if bytes > SCREEN_RING_MAX_FRAME_BYTES {
            return Err(RingError::FrameTooLarge { bytes });
        }

        self.frames.push_back(RingFrame { frame_seq, datagrams, bytes });
        self.bytes = self.bytes.saturating_add(bytes);
        self.next_seq = Some(frame_seq.wrapping_add(1));
        self.evict();
        Ok(())
    }

    /// 缓冲期望记录的下一个帧序号；空缓冲返回 `None`。
    pub fn next_seq_to_record(&self) -> Option<u32> {
        self.next_seq
    }

    /// 按帧序号取整帧。
    pub fn get(&self, frame_seq: u32) -> Option<&RingFrame> {
        self.frames.iter().find(|frame| frame.frame_seq == frame_seq)
    }

    /// 按帧序号 + 分片下标取单个数据报。
    pub fn datagram(&self, frame_seq: u32, frag_idx: usize) -> Option<&[u8]> {
        self.get(frame_seq).and_then(|frame| frame.datagram(frag_idx))
    }

    /// 缓冲里当前有多少帧。
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// 缓冲是否为空。
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// 当前占用字节数。
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// 是否还能为该帧序号提供重传。
    pub fn contains(&self, frame_seq: u32) -> bool {
        self.get(frame_seq).is_some()
    }

    /// 清空缓冲；agent 重连或切换分辨率时调用。
    pub fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
        self.next_seq = None;
    }

    /// 按帧数与字节数双重上限淘汰最旧的帧。
    fn evict(&mut self) {
        while self.frames.len() > SCREEN_RING_MAX_FRAMES || self.bytes > SCREEN_RING_MAX_BYTES {
            let Some(dropped) = self.frames.pop_front() else {
                // 队列已空但计数仍超限，只可能是账目坏了；直接归零自愈。
                self.bytes = 0;
                return;
            };
            self.bytes = self.bytes.saturating_sub(dropped.bytes);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 造一个占 `bytes` 字节的单包帧。
    fn frame_of(frame_seq: u32, bytes: usize) -> (u32, Vec<Vec<u8>>) {
        (frame_seq, vec![vec![0xAAu8; bytes]])
    }

    #[test]
    fn records_and_reads_back() {
        let mut ring = RetransmitRing::new();
        ring.record(7, vec![b"first".to_vec(), b"second".to_vec()]).unwrap();

        assert_eq!(ring.len(), 1);
        assert_eq!(ring.next_seq_to_record(), Some(8));
        assert_eq!(ring.datagram(7, 0), Some(b"first".as_slice()));
        assert_eq!(ring.datagram(7, 1), Some(b"second".as_slice()));
        assert_eq!(ring.datagram(7, 2), None);
        assert_eq!(ring.datagram(6, 0), None);
    }

    #[test]
    fn rejects_non_monotonic_sequence() {
        let mut ring = RetransmitRing::new();
        ring.record(3, vec![vec![1]]).unwrap();

        let err = ring.record(3, vec![vec![2]]).unwrap_err();
        assert_eq!(err, RingError::NonMonotonic { expected: 4, got: 3 });

        let err = ring.record(9, vec![vec![2]]).unwrap_err();
        assert_eq!(err, RingError::NonMonotonic { expected: 4, got: 9 });
    }

    #[test]
    fn evicts_oldest_beyond_frame_limit() {
        let mut ring = RetransmitRing::new();
        for seq in 0..(SCREEN_RING_MAX_FRAMES as u32 + 3) {
            let (seq, datagrams) = frame_of(seq, 16);
            ring.record(seq, datagrams).unwrap();
        }

        assert_eq!(ring.len(), SCREEN_RING_MAX_FRAMES);
        // 最早的三帧应被淘汰。
        assert!(!ring.contains(0));
        assert!(!ring.contains(2));
        assert!(ring.contains(3));
        assert!(ring.contains(SCREEN_RING_MAX_FRAMES as u32 + 2));
    }

    #[test]
    fn evicts_by_byte_budget() {
        let mut ring = RetransmitRing::new();
        // 每帧略大于预算的 1/4：4 帧超预算，只能保留 3 帧。
        let chunk = SCREEN_RING_MAX_BYTES / 4 + 1;
        for seq in 0..4u32 {
            let (seq, datagrams) = frame_of(seq, chunk);
            ring.record(seq, datagrams).unwrap();
        }

        assert!(ring.bytes() <= SCREEN_RING_MAX_BYTES);
        assert_eq!(ring.len(), 3);
        assert!(!ring.contains(0));
    }

    #[test]
    fn rejects_frame_larger_than_whole_ring() {
        let mut ring = RetransmitRing::new();
        let (seq, datagrams) = frame_of(0, SCREEN_RING_MAX_FRAME_BYTES + 1);

        let err = ring.record(seq, datagrams).unwrap_err();
        assert_eq!(err, RingError::FrameTooLarge { bytes: SCREEN_RING_MAX_FRAME_BYTES + 1 });
        assert!(ring.is_empty());
        assert_eq!(ring.next_seq_to_record(), None);
    }

    #[test]
    fn clear_resets_sequence_accounting() {
        let mut ring = RetransmitRing::new();
        ring.record(0, vec![vec![1, 2, 3]]).unwrap();
        ring.clear();

        assert!(ring.is_empty());
        assert_eq!(ring.bytes(), 0);
        assert_eq!(ring.next_seq_to_record(), None);
        // 清空后允许从任意序号重新开始（重连场景）。
        ring.record(1000, vec![vec![4]]).unwrap();
        assert!(ring.contains(1000));
    }

    #[test]
    fn byte_accounting_matches_stored_payloads() {
        let mut ring = RetransmitRing::new();
        ring.record(0, vec![vec![0u8; 100], vec![0u8; 23]]).unwrap();
        ring.record(1, vec![vec![0u8; 7]]).unwrap();

        let expected: usize = 100 + 23 + 7;
        assert_eq!(ring.bytes(), expected);
    }

    #[test]
    fn frame_seq_wraps_from_u32_max_to_zero() {
        let mut ring = RetransmitRing::new();
        ring.record(u32::MAX, vec![vec![0x01]]).unwrap();
        // wrapping_add：u32::MAX 的下一帧必须是 0。
        assert_eq!(ring.next_seq_to_record(), Some(0));
        ring.record(0, vec![vec![0x02]]).unwrap();
        assert_eq!(ring.len(), 2);
        assert!(ring.contains(u32::MAX));
        assert!(ring.contains(0));
    }
}
