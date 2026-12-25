//! SmartLink UDP 分片重组。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §4.2 / §4.3 / §4.4（U1 + U2）。
//!
//! 职责边界：本模块只做「按帧收集分片 + 计时」，**不做 FEC 数学**，
//! 也不碰 socket 与时钟。收到分片就入账；到解码时限把半成品交给 FEC 层；
//! 到丢弃窗口还没齐就整帧作废并报告缺片数。这样 FEC 与重组各自的单测
//! 互不干扰，出问题时能立刻判断是「收不齐」还是「算不出」。
//!
//! 所有时间都是调用方传入的 `now_us`（微秒）。模块内部不读系统时钟，
//! 单测可以随便拨表，也不会因为机器卡顿导致超时行为不稳定。

use std::collections::BTreeMap;

/// 解码时限，单位微秒。
///
/// 30 ms ≈ 1 帧（30 fps）。P 帧等更久没有意义：等到的帧已经错过显示时机。
/// 到点后把现有分片交给 FEC 尝试恢复，恢复不出再等 NACK。
pub const SCREEN_FRAME_DECODE_DEADLINE_US: u64 = 30_000;

/// 整帧丢弃窗口，单位微秒。
///
/// 200 ms = 最坏 RTT。超过这个时间还没收齐，说明这一帧要么被 NACK 丢了，
/// 要么对端已经推进到更晚的帧；再留着只是白占内存。
pub const SCREEN_FRAME_DROP_TIMEOUT_US: u64 = 200_000;

/// 同时pending 的帧数上限。
///
/// 26 fps 下 200 ms 最多 6 帧，取 8 留出乱序与硬编码器突发余量。
pub const SCREEN_REASSEMBLY_MAX_PENDING_FRAMES: usize = 8;

/// 单帧允许的最大分片数。
///
/// 多 FEC 块大帧最多 16 块 × 255 片（合计 4080 片，最大约 4.3 MiB 原始
/// 帧），覆盖 4K 高复杂度 IDR。这个上限仍然挡住伪造 `frag_cnt=65535`
/// 造成的内存放大：不设限的话一个空包就能让对端预分配 65536 个槽位。
/// 数值必须与 `fec::FEC_MULTI_BLOCK_TOTAL_SHARDS *
/// fec::FEC_MULTI_BLOCK_MAX_BLOCKS` 保持一致。
pub const SCREEN_REASSEMBLY_MAX_SHARDS: usize = 255 * 16;

/// 单 agent 重组缓冲区允许同时持有的未完成分片总字节上限（8 MiB）。
///
/// 最大单帧 16 块满片约 4.7 MiB，8 MiB 能完整容纳 4K IDR 再挂几个 P 帧；
/// 超过时优先淘汰最旧未完成帧，避免异常/恶意流量把单个 agent 的重组内存
/// 无界放大。
pub const SCREEN_REASSEMBLY_MAX_PENDING_BYTES: usize = 8 * 1024 * 1024;

/// 单次 NACK 最多点名多少个缺失分片（普通单块帧）。
///
/// 64 × 2 字节 = 128 字节，远小于 1200 字节的载荷上限，也给未来的扩展字段
/// 留了空间。缺片超过这个数说明是突发丢包，NACK 也补不回来，直接等 IDR。
pub const SCREEN_NACK_MAX_MISSING: usize = 64;

/// 大帧（多 FEC 块）单次 NACK 可点名的缺失分片上限。
///
/// 255 条 = 512 字节，且不超过 NACK 载荷里 count 字段的 u8 上限；1020 片
/// 依赖帧丢 3% 约 31 片，放大到 255 足够覆盖中等突发，避免大关键帧只能
/// 靠下一帧 IDR 重来。
pub const SCREEN_NACK_LARGE_FRAME_MAX_MISSING: usize = 255;

/// NACK 最多发几轮（普通单块帧）。
///
/// §4.4 明确「最多 1 轮」：200 ms 一个来回等于 6 帧，补回来的帧参考链已断。
pub const SCREEN_NACK_MAX_ROUNDS: u8 = 1;

/// 大帧 NACK 最多发几轮。
///
/// 大帧重组窗口已按分片数放宽，允许多一轮补片；普通小帧仍保持 1 轮。
pub const SCREEN_NACK_LARGE_FRAME_MAX_ROUNDS: u8 = 2;

/// 单块帧的分片上限；超过它按多 FEC 块大帧处理。
pub const SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS: u16 = 255;

/// 允许帧序号乱序到达的最大帧数差。
///
/// 链路抖动会让相邻帧首片互换先后；若见到 k 帧就把 k-1 帧一律判陈旧，
/// 3% 丢包 + 200ms RTT 抖动下会整帧丢弃。4 帧（60fps 约 67ms、30fps
/// 约 133ms）覆盖相邻帧乱序，同时仍挡住真正迟到的旧帧与 NACK 回包。
pub const SCREEN_REASSEMBLY_REORDER_TOLERANCE_FRAMES: u32 = 4;

/// 大帧解码时限按分片数追加的预算，单位微秒/片。
///
/// 1020 片追加约 612 ms（总时限约 642 ms），避免大关键帧还在陆续到达时
/// 30 ms 就过早触发 FEC / NACK。
const LARGE_FRAME_DEADLINE_PER_SHARD_US: u64 = 600;

/// 大帧丢弃窗口按分片数追加的预算，单位微秒/片。
///
/// 1020 片追加约 1.53 s（总窗口约 1.73 s），覆盖 10 Mbps 链路传输约 1.2 MiB
/// IDR 所需的时间；小帧仍严格保持 200 ms 丢弃窗口。
const LARGE_FRAME_DROP_TIMEOUT_PER_SHARD_US: u64 = 1_500;

/// 普通帧的解码时限，单位微秒。
pub const fn frame_decode_deadline_us(frag_cnt: u16) -> u64 {
    if frag_cnt <= SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS {
        return SCREEN_FRAME_DECODE_DEADLINE_US;
    }
    let extra = (frag_cnt - SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS) as u64;
    SCREEN_FRAME_DECODE_DEADLINE_US + extra.saturating_mul(LARGE_FRAME_DEADLINE_PER_SHARD_US)
}

/// 按帧分片数计算丢弃窗口，单位微秒。
pub const fn frame_drop_timeout_us(frag_cnt: u16) -> u64 {
    if frag_cnt <= SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS {
        return SCREEN_FRAME_DROP_TIMEOUT_US;
    }
    let extra = (frag_cnt - SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS) as u64;
    SCREEN_FRAME_DROP_TIMEOUT_US + extra.saturating_mul(LARGE_FRAME_DROP_TIMEOUT_PER_SHARD_US)
}

/// 按帧分片数选择 NACK 最大轮数。
pub const fn frame_nack_max_rounds(frag_cnt: u16) -> u8 {
    if frag_cnt <= SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS {
        SCREEN_NACK_MAX_ROUNDS
    } else {
        SCREEN_NACK_LARGE_FRAME_MAX_ROUNDS
    }
}

/// 重组阶段拒绝一次分片的原因。
///
/// 全部视为「本片作废」，不是会传染的状态错误：丢掉这一片，下一片继续处理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReassemblyError {
    /// 帧头声明的分片数超过 [`SCREEN_REASSEMBLY_MAX_SHARDS`]。
    TooManyShards {
        /// 帧头里写的 `frag_cnt`。
        declared: u16,
    },
    /// 本片加入后会超过单 agent 重组字节预算。
    PendingBytesExceeded {
        /// 当前已占用的未完成分片字节数。
        used: usize,
        /// 本次分片载荷字节数。
        incoming: usize,
        /// 单 agent 字节上限。
        limit: usize,
    },
    /// 帧序号已经落后于当前推进位置，属于迟到的旧帧。
    StaleFrame {
        /// 本片所属的帧序号。
        frame_seq: u32,
        /// 当前已见过的最新帧序号。
        newest: u32,
    },
    /// 同一帧的两片声明了不同的分片总数，说明链路数据被破坏。
    FragmentCountMismatch {
        /// 先到的片声明的总数。
        expected: u16,
        /// 后到的片声明的总数。
        got: u16,
    },
}

impl std::fmt::Display for ReassemblyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyShards { declared } => {
                write!(
                    f,
                    "frag_cnt {declared} exceeds reassembly limit {SCREEN_REASSEMBLY_MAX_SHARDS}"
                )
            }
            Self::PendingBytesExceeded { used, incoming, limit } => write!(
                f,
                "pending reassembly bytes {used} + {incoming} exceed per-agent limit {limit}"
            ),
            Self::StaleFrame { frame_seq, newest } => {
                write!(f, "stale frame_seq {frame_seq} behind newest {newest}")
            }
            Self::FragmentCountMismatch { expected, got } => {
                write!(f, "frag_cnt mismatch within frame: {expected} vs {got}")
            }
        }
    }
}

impl std::error::Error for ReassemblyError {}

/// 一帧的分片集合（可能不完整）。
///
/// `shards` 的长度恒等于帧头声明的 `shard_cnt`，每个位置要么是载荷，
/// 要么是 `None` 表示还没收到。保持这个形状是为了让 FEC 层可以直接
/// 按「数据片 / 校验片」下标取值，不必再做一次映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameShards {
    /// 帧序号。
    pub frame_seq: u32,
    /// 是否关键帧（任一分片带 IDR 标志即为真）。
    pub is_idr: bool,
    /// 该帧声明的分片总数（含 FEC 校验片）。
    pub shard_cnt: u16,
    /// 按下标存放的分片载荷。
    pub shards: Vec<Option<Vec<u8>>>,
    /// 已收到的分片数量，等于 `shards` 里 `Some` 的个数。
    pub received: usize,
}

impl FrameShards {
    /// 是否已收齐全部分片。
    pub fn is_complete(&self) -> bool {
        self.received == self.shards.len()
    }

    /// 还缺多少片。
    pub fn missing_count(&self) -> usize {
        self.shards.len().saturating_sub(self.received)
    }

    /// 列出缺失分片的下标，升序。
    pub fn missing_indexes(&self) -> Vec<usize> {
        self.shards
            .iter()
            .enumerate()
            .filter_map(|(index, shard)| shard.is_none().then_some(index))
            .collect()
    }

    /// 取第 `index` 片；缺失或越界返回 `None`。
    pub fn shard(&self, index: usize) -> Option<&[u8]> {
        self.shards.get(index).and_then(|slot| slot.as_deref())
    }
}

/// 收到一片之后的即时结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    /// 已入账，但这一帧还没收齐。
    Accepted,
    /// 这一片正好补齐整帧，`FrameShards` 就是完整帧。
    Complete(FrameShards),
    /// 已过 30 ms 解码时限后又补到新分片，缺口缩小，可再试一次 FEC。
    ///
    /// 抖动链路上首轮 FEC 可能因个别分片晚到而失败；后续分片在
    /// 200 ms 丢弃窗口内陆续到达时，每缩小一次缺口就重试解码，
    /// 不必等到整帧收齐或 NACK 回包。
    RetryDeadline(FrameShards),
    /// 这一片之前已经收到过，直接忽略。
    Duplicate,
    /// 本片被拒绝，`FrameShards` 未受影响。
    Rejected(ReassemblyError),
}

/// 由定时轮询产生的帧级事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssemblyEvent {
    /// 到达 30 ms 解码时限但仍缺片：交给 FEC 尝试恢复。
    ///
    /// 事件只在首次越过时限时产生一次，帧仍留在表里等后续分片。
    Deadline(FrameShards),
    /// 到达 200 ms 丢弃窗口：整帧作废。
    Dropped {
        /// 被丢弃的帧序号。
        frame_seq: u32,
        /// 丢弃时还缺多少片。
        missing: usize,
    },
}

/// 一次 NACK 请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NackRequest {
    /// 需要补发的帧序号。
    pub frame_seq: u32,
    /// 缺失分片下标列表，升序。
    pub missing: Vec<u16>,
    /// 这是该帧的第几轮 NACK，从 1 开始。
    pub round: u8,
}

/// 表内一帧的重组状态。
#[derive(Debug)]
struct PendingFrame {
    /// 帧头声明的分片总数。
    frag_cnt: u16,
    /// 是否已看到 IDR 标志。
    is_idr: bool,
    /// 首个分片到达的时间，单位微秒。
    first_seen_us: u64,
    /// 按下标存放的分片。
    shards: Vec<Option<Vec<u8>>>,
    /// 已收片数。
    received: usize,
    /// 是否已经上报过 30 ms 解码时限事件。
    deadline_reported: bool,
    /// 过时限后最近一次交给 FEC 解码时的缺失片数。
    ///
    /// 只有缺口比它更小才再次发出 [`IngestOutcome::RetryDeadline`]，
    /// 避免每个迟到分片都重复克隆整帧快照。
    last_retry_missing: usize,
    /// 已发出的 NACK 轮数。
    nack_rounds: u8,
    /// 已收集分片的载荷字节数，用于单 agent 字节预算核算。
    bytes: usize,
}

impl PendingFrame {
    /// 转成对外暴露的只读快照。
    fn snapshot(&self, frame_seq: u32) -> FrameShards {
        FrameShards {
            frame_seq,
            is_idr: self.is_idr,
            shard_cnt: self.frag_cnt,
            shards: self.shards.clone(),
            received: self.received,
        }
    }
}

/// 单 agent 的分片重组器。
///
/// 一个 agent 一个实例：`frame_seq` 只在同一会话内单调，多个 agent 的
/// 序号会互相穿插。调用方按 `agent_id` 各持一份即可。
#[derive(Debug, Default)]
pub struct FrameReassembler {
    /// 按帧序号升序存放的未完成帧。
    pending: BTreeMap<u32, PendingFrame>,
    /// 已见过的最新帧序号，用于识别迟到的旧帧。
    newest_seq: Option<u32>,
    /// 因表满而被动淘汰的帧，`poll` 时作为 `Dropped` 事件补报。
    overflow_drops: Vec<(u32, usize)>,
    /// 当前所有未完成帧已收集分片的载荷字节总和。
    pending_bytes: usize,
}

impl FrameReassembler {
    /// 新建一个空重组器。
    pub const fn new() -> Self {
        Self {
            pending: BTreeMap::new(),
            newest_seq: None,
            overflow_drops: Vec::new(),
            pending_bytes: 0,
        }
    }

    /// 投入一片。
    ///
    /// `payload` 是**解密后**的分片载荷；调用方负责先用 UDP 头里的
    /// `agent_id` 查密钥并解密，再调用这里。
    pub fn ingest(
        &mut self,
        frame_seq: u32,
        frag_idx: u16,
        frag_cnt: u16,
        is_idr: bool,
        payload: &[u8],
        now_us: u64,
    ) -> IngestOutcome {
        if usize::from(frag_cnt) > SCREEN_REASSEMBLY_MAX_SHARDS {
            return IngestOutcome::Rejected(ReassemblyError::TooManyShards { declared: frag_cnt });
        }

        if let Some(newest) = self.newest_seq
            && frame_seq < newest
            && newest.saturating_sub(frame_seq) > SCREEN_REASSEMBLY_REORDER_TOLERANCE_FRAMES
            && !self.pending.contains_key(&frame_seq)
        {
            // 落后超过乱序容忍窗口的旧帧：显示时机已经过去，收它没有意义。
            return IngestOutcome::Rejected(ReassemblyError::StaleFrame { frame_seq, newest });
        }

        if let Some(pending) = self.pending.get(&frame_seq)
            && pending.frag_cnt != frag_cnt
        {
            return IngestOutcome::Rejected(ReassemblyError::FragmentCountMismatch {
                expected: pending.frag_cnt,
                got: frag_cnt,
            });
        }

        let is_new_frame = !self.pending.contains_key(&frame_seq);
        if is_new_frame {
            self.make_room();
        }
        self.make_byte_room(frame_seq, payload.len());
        if self.pending_bytes.saturating_add(payload.len()) > SCREEN_REASSEMBLY_MAX_PENDING_BYTES {
            return IngestOutcome::Rejected(ReassemblyError::PendingBytesExceeded {
                used: self.pending_bytes,
                incoming: payload.len(),
                limit: SCREEN_REASSEMBLY_MAX_PENDING_BYTES,
            });
        }
        if is_new_frame {
            self.pending.insert(
                frame_seq,
                PendingFrame {
                    frag_cnt,
                    is_idr,
                    first_seen_us: now_us,
                    shards: vec![None; usize::from(frag_cnt)],
                    received: 0,
                    deadline_reported: false,
                    last_retry_missing: 0,
                    nack_rounds: 0,
                    bytes: 0,
                },
            );
        }

        self.newest_seq = Some(self.newest_seq.map_or(frame_seq, |newest| newest.max(frame_seq)));

        // 上面刚保证过这一帧存在，取不到属于内部状态错误；这里用 let-else
        // 把「不可能」显式表达出来，而不是 panic 让整个 agent 陪葬。
        let Some(pending) = self.pending.get_mut(&frame_seq) else {
            return IngestOutcome::Rejected(ReassemblyError::StaleFrame { frame_seq, newest: 0 });
        };

        let index = usize::from(frag_idx);
        let Some(slot) = pending.shards.get_mut(index) else {
            // 帧头解析阶段已保证 frag_idx < frag_cnt，走到这里说明调用方传了别的头。
            return IngestOutcome::Rejected(ReassemblyError::FragmentCountMismatch {
                expected: pending.frag_cnt,
                got: frag_idx,
            });
        };

        if slot.is_some() {
            return IngestOutcome::Duplicate;
        }

        let payload_len = payload.len();
        *slot = Some(payload.to_vec());
        pending.received += 1;
        pending.bytes = pending.bytes.saturating_add(payload_len);
        pending.is_idr |= is_idr;
        self.pending_bytes = self.pending_bytes.saturating_add(payload_len);

        if pending.received == pending.shards.len() {
            let Some(done) = self.pending.remove(&frame_seq) else {
                return IngestOutcome::Accepted;
            };
            self.pending_bytes = self.pending_bytes.saturating_sub(done.bytes);
            return IngestOutcome::Complete(done.snapshot(frame_seq));
        }

        if pending.deadline_reported {
            let missing = pending.shards.len().saturating_sub(pending.received);
            if missing < pending.last_retry_missing {
                pending.last_retry_missing = missing;
                return IngestOutcome::RetryDeadline(pending.snapshot(frame_seq));
            }
        }

        IngestOutcome::Accepted
    }

    /// 定时轮询：产生解码时限与丢弃事件。
    ///
    /// 建议每 5 ms 调一次。`Dropped` 事件里带缺片数，便于统计 FEC 是否真的
    /// 救回了帧；只看「帧没出来」无法区分是 FEC 不够还是根本没收到。
    pub fn poll(&mut self, now_us: u64) -> Vec<AssemblyEvent> {
        let mut events: Vec<AssemblyEvent> = self
            .overflow_drops
            .drain(..)
            .map(|(frame_seq, missing)| AssemblyEvent::Dropped { frame_seq, missing })
            .collect();

        let mut expired: Vec<u32> = Vec::new();
        for (&frame_seq, pending) in self.pending.iter_mut() {
            let age_us = now_us.saturating_sub(pending.first_seen_us);
            if age_us >= frame_drop_timeout_us(pending.frag_cnt) {
                expired.push(frame_seq);
                continue;
            }
            if age_us >= frame_decode_deadline_us(pending.frag_cnt) && !pending.deadline_reported {
                pending.deadline_reported = true;
                pending.last_retry_missing = pending.shards.len().saturating_sub(pending.received);
                events.push(AssemblyEvent::Deadline(pending.snapshot(frame_seq)));
            }
        }

        for frame_seq in expired {
            if let Some(pending) = self.pending.remove(&frame_seq) {
                self.pending_bytes = self.pending_bytes.saturating_sub(pending.bytes);
                events.push(AssemblyEvent::Dropped {
                    frame_seq,
                    missing: pending.shards.len().saturating_sub(pending.received),
                });
            }
        }

        events
    }

    /// 生成 NACK 请求。
    ///
    /// 只在「已经过了 30 ms 解码时限、FEC 又没救回来」的帧上发，符合
    /// §4.4 的 FEC → NACK → IDR 顺序。每帧最多发 [`SCREEN_NACK_MAX_ROUNDS`] 轮。
    pub fn nack_hints(&mut self, max_per_frame: usize) -> Vec<NackRequest> {
        self.nack_hints_with_limits(max_per_frame, max_per_frame)
    }

    /// 按普通/大帧分别指定单次 NACK 点名上限生成 NACK 请求。
    ///
    /// 大帧（`frag_cnt > 255`）可以在 600ms 级大帧时限后最多发两轮，
    /// 普通帧保持原有的一轮 64 片限制。
    pub fn nack_hints_with_limits(
        &mut self,
        normal_limit: usize,
        large_limit: usize,
    ) -> Vec<NackRequest> {
        let mut requests = Vec::new();

        for (&frame_seq, pending) in self.pending.iter_mut() {
            if !pending.deadline_reported
                || pending.nack_rounds >= frame_nack_max_rounds(pending.frag_cnt)
            {
                continue;
            }
            let limit = if pending.frag_cnt <= SCREEN_REASSEMBLY_SINGLE_BLOCK_SHARDS {
                normal_limit.min(SCREEN_NACK_MAX_MISSING)
            } else {
                large_limit.min(SCREEN_NACK_LARGE_FRAME_MAX_MISSING)
            };
            let missing: Vec<u16> = pending
                .shards
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| slot.is_none().then_some(index as u16))
                .take(limit)
                .collect();
            if missing.is_empty() {
                continue;
            }
            pending.nack_rounds += 1;
            requests.push(NackRequest { frame_seq, missing, round: pending.nack_rounds });
        }

        requests
    }

    /// 当前还在重组中的帧数。
    pub fn pending_frames(&self) -> usize {
        self.pending.len()
    }

    /// 已见过的最新帧序号。
    pub fn newest_seq(&self) -> Option<u32> {
        self.newest_seq
    }

    /// 清空全部状态；agent 重连或切换分辨率时调用。
    pub fn reset(&mut self) {
        self.pending.clear();
        self.newest_seq = None;
        self.overflow_drops.clear();
        self.pending_bytes = 0;
    }

    /// 表满时淘汰最旧的帧，为新的帧让位。
    ///
    /// 淘汰最新的反而更糟：新帧才是观众要看的画面。被淘汰的帧记进
    /// `overflow_drops`，由下一次 `poll` 补报，避免统计口径悄悄丢事件。
    fn make_room(&mut self) {
        while self.pending.len() >= SCREEN_REASSEMBLY_MAX_PENDING_FRAMES {
            let Some((&oldest, pending)) = self.pending.iter().next() else {
                return;
            };
            let missing = pending.shards.len().saturating_sub(pending.received);
            let bytes = pending.bytes;
            self.pending.remove(&oldest);
            self.pending_bytes = self.pending_bytes.saturating_sub(bytes);
            self.overflow_drops.push((oldest, missing));
        }
    }

    /// 字节预算不足时淘汰最旧的非当前帧。
    ///
    /// 当前正在接收的帧不淘汰，避免永远收不完最新关键帧；淘汰事件同样
    /// 记进 `overflow_drops` 由下一次 `poll` 补报。
    fn make_byte_room(&mut self, current_frame_seq: u32, incoming: usize) {
        while self.pending_bytes.saturating_add(incoming) > SCREEN_REASSEMBLY_MAX_PENDING_BYTES {
            let candidate = self
                .pending
                .iter()
                .find(|(seq, _)| **seq != current_frame_seq)
                .map(|(seq, _)| *seq);
            let Some(candidate) = candidate else {
                return;
            };
            let Some(pending) = self.pending.remove(&candidate) else {
                return;
            };
            let missing = pending.shards.len().saturating_sub(pending.received);
            self.pending_bytes = self.pending_bytes.saturating_sub(pending.bytes);
            self.overflow_drops.push((candidate, missing));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 造一片载荷，内容随下标变化，便于验证拼接顺序。
    fn payload_for(index: u16) -> Vec<u8> {
        vec![index as u8; 4]
    }

    #[test]
    fn in_order_fragments_complete_the_frame() {
        let mut reasm = FrameReassembler::new();
        assert_eq!(reasm.ingest(1, 0, 3, true, &payload_for(0), 0), IngestOutcome::Accepted);
        assert_eq!(reasm.ingest(1, 1, 3, true, &payload_for(1), 1_000), IngestOutcome::Accepted);

        let outcome = reasm.ingest(1, 2, 3, true, &payload_for(2), 2_000);
        let IngestOutcome::Complete(frame) = outcome else {
            panic!("expected complete frame, got {outcome:?}");
        };

        assert_eq!(frame.frame_seq, 1);
        assert!(frame.is_idr);
        assert_eq!(frame.shard_cnt, 3);
        assert_eq!(frame.received, 3);
        assert!(frame.is_complete());
        assert_eq!(frame.shard(0), Some(payload_for(0).as_slice()));
        assert_eq!(frame.shard(2), Some(payload_for(2).as_slice()));
        assert_eq!(reasm.pending_frames(), 0);
    }

    #[test]
    fn out_of_order_fragments_still_complete() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(5, 2, 3, false, &payload_for(2), 0);
        reasm.ingest(5, 0, 3, false, &payload_for(0), 0);

        let outcome = reasm.ingest(5, 1, 3, false, &payload_for(1), 0);
        assert!(matches!(outcome, IngestOutcome::Complete(_)));
    }

    #[test]
    fn duplicate_fragment_is_ignored() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 2, false, &payload_for(0), 0);

        assert_eq!(reasm.ingest(1, 0, 2, false, &payload_for(0), 10), IngestOutcome::Duplicate);
        assert_eq!(reasm.pending_frames(), 1);
    }

    #[test]
    fn deadline_is_reported_once_after_30ms() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 4, false, &payload_for(0), 1_000);

        assert!(reasm.poll(1_000 + SCREEN_FRAME_DECODE_DEADLINE_US - 1).is_empty());

        let events = reasm.poll(1_000 + SCREEN_FRAME_DECODE_DEADLINE_US);
        assert_eq!(events.len(), 1);
        let AssemblyEvent::Deadline(frame) = &events[0] else {
            panic!("expected deadline event, got {events:?}");
        };
        assert_eq!(frame.missing_indexes(), vec![1, 2, 3]);

        // 第二次轮询不得重复上报同一帧。
        assert!(reasm.poll(1_000 + SCREEN_FRAME_DECODE_DEADLINE_US + 1).is_empty());
    }

    #[test]
    fn frame_is_dropped_after_200ms() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(3, 0, 3, true, &payload_for(0), 0);
        reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);

        let events = reasm.poll(SCREEN_FRAME_DROP_TIMEOUT_US);
        assert_eq!(events, vec![AssemblyEvent::Dropped { frame_seq: 3, missing: 2 }]);
        assert_eq!(reasm.pending_frames(), 0);
    }

    #[test]
    fn late_fragment_after_deadline_requests_fec_retry() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(5, 0, 3, false, &payload_for(0), 0);
        let deadline = reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);
        assert!(matches!(deadline.as_slice(), [AssemblyEvent::Deadline(_)]));

        // 过时限后补到新片：缺口从 2 缩到 1，应再给 FEC 一次机会。
        let outcome = reasm.ingest(5, 1, 3, false, &payload_for(1), 40_000);
        let IngestOutcome::RetryDeadline(shards) = outcome else {
            panic!("expected RetryDeadline, got {outcome:?}");
        };
        assert_eq!(shards.missing_count(), 1);
        assert_eq!(reasm.pending_frames(), 1);
    }

    #[test]
    fn late_fragment_after_deadline_still_completes() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 2, false, &payload_for(0), 0);
        reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);

        let outcome = reasm.ingest(1, 1, 2, false, &payload_for(1), 40_000);
        assert!(matches!(outcome, IngestOutcome::Complete(_)));
    }

    #[test]
    fn accepts_adjacent_frame_reordering_within_tolerance() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(10, 0, 2, false, &payload_for(0), 0);

        // 抖动链路上相邻帧首片互换先后很常见，不能整帧判陈旧。
        let outcome = reasm.ingest(9, 1, 2, false, &payload_for(1), 0);
        assert!(matches!(outcome, IngestOutcome::Accepted));
        assert_eq!(reasm.pending_frames(), 2);
    }

    #[test]
    fn rejects_stale_frame_sequence_beyond_tolerance() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(10, 0, 2, false, &payload_for(0), 0);

        let stale_seq = 10 - SCREEN_REASSEMBLY_REORDER_TOLERANCE_FRAMES - 1;
        let outcome = reasm.ingest(stale_seq, 1, 2, false, &payload_for(1), 0);
        assert_eq!(
            outcome,
            IngestOutcome::Rejected(ReassemblyError::StaleFrame {
                frame_seq: stale_seq,
                newest: 10
            })
        );
    }

    #[test]
    fn rejects_inconsistent_fragment_count() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 3, false, &payload_for(0), 0);

        let outcome = reasm.ingest(1, 1, 4, false, &payload_for(1), 0);
        assert_eq!(
            outcome,
            IngestOutcome::Rejected(ReassemblyError::FragmentCountMismatch { expected: 3, got: 4 })
        );
    }

    #[test]
    fn rejects_absurd_fragment_count() {
        let mut reasm = FrameReassembler::new();
        let declared = SCREEN_REASSEMBLY_MAX_SHARDS as u16 + 1;

        let outcome = reasm.ingest(1, 0, declared, false, &payload_for(0), 0);
        assert_eq!(outcome, IngestOutcome::Rejected(ReassemblyError::TooManyShards { declared }));
        assert_eq!(reasm.pending_frames(), 0);
    }

    #[test]
    fn pending_overflow_evicts_oldest_and_reports_it() {
        let mut reasm = FrameReassembler::new();
        for seq in 0..SCREEN_REASSEMBLY_MAX_PENDING_FRAMES as u32 {
            reasm.ingest(seq, 0, 2, false, &payload_for(0), 0);
        }
        // 再开一帧，最旧的 0 号应被淘汰。
        reasm.ingest(SCREEN_REASSEMBLY_MAX_PENDING_FRAMES as u32, 0, 2, false, &payload_for(0), 0);

        assert_eq!(reasm.pending_frames(), SCREEN_REASSEMBLY_MAX_PENDING_FRAMES);
        let events = reasm.poll(0);
        assert_eq!(events, vec![AssemblyEvent::Dropped { frame_seq: 0, missing: 1 }]);
    }

    #[test]
    fn nack_is_only_sent_after_deadline_and_only_once() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 4, false, &payload_for(0), 0);

        // 还没到解码时限，不得发 NACK。
        assert!(reasm.nack_hints(SCREEN_NACK_MAX_MISSING).is_empty());

        reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);
        let requests = reasm.nack_hints(SCREEN_NACK_MAX_MISSING);
        assert_eq!(requests, vec![NackRequest { frame_seq: 1, missing: vec![1, 2, 3], round: 1 }]);

        // 已发过 1 轮，第二轮必须为空。
        assert!(reasm.nack_hints(SCREEN_NACK_MAX_MISSING).is_empty());
    }

    #[test]
    fn nack_missing_list_is_capped() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 40, false, &payload_for(0), 0);
        reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);

        let requests = reasm.nack_hints(8);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].missing.len(), 8);
        assert_eq!(requests[0].missing, (1..9).collect::<Vec<u16>>());
    }

    #[test]
    fn large_frame_timeout_scales_and_nack_allows_more_shards_and_rounds() {
        let frag_cnt = 1020u16;
        assert!(frame_decode_deadline_us(frag_cnt) > SCREEN_FRAME_DECODE_DEADLINE_US);
        assert!(frame_drop_timeout_us(frag_cnt) > SCREEN_FRAME_DROP_TIMEOUT_US);
        assert_eq!(frame_nack_max_rounds(frag_cnt), SCREEN_NACK_LARGE_FRAME_MAX_ROUNDS);

        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, frag_cnt, true, &payload_for(0), 0);
        // 30 ms 不再提前触发大帧 deadline；到按分片数放宽后的时限才触发。
        assert!(reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US).is_empty());
        let deadline = frame_decode_deadline_us(frag_cnt);
        let events = reasm.poll(deadline);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], AssemblyEvent::Deadline(_)));

        // 大帧单次 NACK 最多点名 255 片，并且允许第二轮。
        let first = reasm
            .nack_hints_with_limits(SCREEN_NACK_MAX_MISSING, SCREEN_NACK_LARGE_FRAME_MAX_MISSING);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].missing.len(), SCREEN_NACK_LARGE_FRAME_MAX_MISSING);
        assert_eq!(first[0].round, 1);
        let second = reasm
            .nack_hints_with_limits(SCREEN_NACK_MAX_MISSING, SCREEN_NACK_LARGE_FRAME_MAX_MISSING);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].round, 2);
        assert!(
            reasm
                .nack_hints_with_limits(
                    SCREEN_NACK_MAX_MISSING,
                    SCREEN_NACK_LARGE_FRAME_MAX_MISSING
                )
                .is_empty()
        );

        // 大帧丢弃窗口也随分片数放宽。
        let mut drop_reasm = FrameReassembler::new();
        drop_reasm.ingest(2, 0, frag_cnt, true, &payload_for(0), 0);
        assert!(drop_reasm.poll(SCREEN_FRAME_DROP_TIMEOUT_US).is_empty());
        let drop_timeout = frame_drop_timeout_us(frag_cnt);
        let events = drop_reasm.poll(drop_timeout);
        assert!(events.iter().any(|event| matches!(
            event,
            AssemblyEvent::Dropped { frame_seq: 2, missing } if *missing == usize::from(frag_cnt) - 1
        )));
    }

    #[test]
    fn pending_byte_budget_evicts_oldest_and_frees_accounting() {
        let mut reasm = FrameReassembler::new();
        let large = vec![0xABu8; SCREEN_REASSEMBLY_MAX_PENDING_BYTES / 2 + 1];
        assert!(matches!(reasm.ingest(1, 0, 2, true, &large, 0), IngestOutcome::Accepted));
        assert!(reasm.pending_bytes > SCREEN_REASSEMBLY_MAX_PENDING_BYTES / 2);
        // 第二帧同样大：总字节超预算，必须淘汰最旧的第一帧。
        assert!(matches!(reasm.ingest(2, 0, 2, true, &large, 0), IngestOutcome::Accepted));
        assert_eq!(reasm.pending_frames(), 1);
        let events = reasm.poll(0);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AssemblyEvent::Dropped { frame_seq: 1, missing: 1 }))
        );
        // 第二帧补齐后字节账必须归零。
        let outcome = reasm.ingest(2, 1, 2, true, &payload_for(1), 1_000);
        assert!(matches!(outcome, IngestOutcome::Complete(_)));
        assert_eq!(reasm.pending_bytes, 0);
    }

    #[test]
    fn idr_flag_is_ored_across_fragments() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 2, false, &payload_for(0), 0);

        let outcome = reasm.ingest(1, 1, 2, true, &payload_for(1), 0);
        let IngestOutcome::Complete(frame) = outcome else {
            panic!("expected complete frame");
        };
        assert!(frame.is_idr);
    }

    #[test]
    fn reset_clears_everything() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 2, false, &payload_for(0), 0);
        reasm.reset();

        assert_eq!(reasm.pending_frames(), 0);
        assert_eq!(reasm.newest_seq(), None);
        // 复位后允许重新从序号 1 开始。
        assert_eq!(reasm.ingest(1, 0, 2, false, &payload_for(0), 0), IngestOutcome::Accepted);
    }

    #[test]
    fn missing_indexes_are_ascending() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 3, 5, false, &payload_for(3), 0);
        reasm.ingest(1, 1, 5, false, &payload_for(1), 0);

        let events = reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);
        let AssemblyEvent::Deadline(frame) = &events[0] else {
            panic!("expected deadline event");
        };
        assert_eq!(frame.missing_indexes(), vec![0, 2, 4]);
    }

    #[test]
    fn duplicate_fragment_counts_once_across_three_shards() {
        // 三片帧里重复投同一片：received 只能加一次，否则会提前判完成。
        let mut reasm = FrameReassembler::new();
        reasm.ingest(1, 0, 3, false, &payload_for(0), 0);
        assert_eq!(reasm.ingest(1, 0, 3, false, &payload_for(0), 10), IngestOutcome::Duplicate);
        assert_eq!(reasm.ingest(1, 1, 3, false, &payload_for(1), 20), IngestOutcome::Accepted);
        let outcome = reasm.ingest(1, 2, 3, false, &payload_for(2), 30);
        let IngestOutcome::Complete(frame) = outcome else {
            panic!("expected complete frame");
        };
        assert_eq!(frame.received, 3);
        assert_eq!(frame.shard_cnt, 3);
    }

    #[test]
    fn no_last_frag_signal_means_missing_tail_waits_for_deadline() {
        // 现状钉住：ingest 没有 flags 参数，接收端根本不读 LAST_FRAG；
        // 末片缺失只能在 30 ms 上报 Deadline、200 ms 丢弃。
        let mut reasm = FrameReassembler::new();
        reasm.ingest(7, 0, 2, false, &payload_for(0), 0);
        assert!(reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US - 1).is_empty());
        let events = reasm.poll(SCREEN_FRAME_DECODE_DEADLINE_US);
        assert!(matches!(events.as_slice(), [AssemblyEvent::Deadline(_)]));
    }

    #[test]
    fn timeout_clears_pending_frame_but_keeps_newest_seq() {
        let mut reasm = FrameReassembler::new();
        reasm.ingest(9, 0, 4, false, &payload_for(0), 0);
        let events = reasm.poll(SCREEN_FRAME_DROP_TIMEOUT_US);
        assert_eq!(events, vec![AssemblyEvent::Dropped { frame_seq: 9, missing: 3 }]);
        assert_eq!(reasm.pending_frames(), 0);
        // 丢弃后 newest_seq 仍保留，供乱序窗口判断是否还有更旧帧可收。
        assert_eq!(reasm.newest_seq(), Some(9));
    }
}
