//! SmartLink 屏幕 UDP 通道状态机。
//!
//! 模块边界：本文件只做「一帧进、一组数据报出」的纯状态机转换。不 spawn
//! 任务、不 await、不持有 socket、不读系统时钟；所有时间点由调用方以单调
//! 微秒 `now_us` 传入，因此单测可以精确验证 30 ms 解码时限、10 s 心跳和
//! 30 s 判死，不依赖 `sleep`。
//!
//! # 发送流水线
//!
//! ```text
//! 帧字节 → FEC 编码（单块动态扩片；超大帧切成多个 224+31 片的 FEC 块）
//!        → 逐片 AES-256-GCM 封装（头作 AAD，全局 frag_idx 保证 nonce 唯一）
//!        → 重传环形缓冲（存已封好的完整数据报）→ 发件箱
//! ```
//!
//! 顺序不可颠倒。环形缓冲存的是**封装后的完整数据报**，因此 NACK 重传只需
//! 把包头的重传标志位置 1，不必解密再重新加密：CTR 模式的 nonce 只由
//! `(frame_seq, frag_idx)` 决定，同一片重复封装得到的密文完全一致，重发
//! 原包与重新封装等价，但省两次 AES 运算。
//!
//! # 接收流水线
//!
//! ```text
//! 数据报 → 校验 agent_id → 解密 → 按 datagram_type 分派
//!   数据片   → 分片重组 → 收齐直接解码 / 30 ms 到期尝试 FEC / 200 ms 丢弃
//!   NACK     → 从环形缓冲取片、置重传标志、塞回发件箱
//!   IDR 请求 → 上报 `ChannelAction::IdrRequested`，由编码侧决定何时编关键帧
//!   保活     → 刷新对端活跃时刻
//! ```
//!
//! 只有「收齐后 FEC 解码仍失败」的帧才会进入 NACK 流程；FEC 已经救回来的
//! 帧不发 NACK，避免把重复片再拉一遍。
//!
//! # NACK 报文线上格式（协议契约，U2 只复用不重定义）
//!
//! ```text
//! 头:   datagram_type = Nack, flags = 0, frame_seq = 目标帧,
//!       frag_idx = 0, frag_cnt = 1
//! 载荷: [round u8][count u8][frag_idx u16 大端] × count
//! ```
//!
//! `count` 上限为 [`SCREEN_NACK_MAX_MISSING`]（64），与
//! `FrameReassembler::nack_hints` 的 `limit` 对齐。控制包统一写成
//! `frag_idx = 0, frag_cnt = 1`：包头编码器拒绝 `frag_cnt = 0`，而控制包
//! 没有分片语义，用「单分片」占位是最省事且不违反校验的写法。
//!
//! # 帧序号与 nonce 空间
//!
//! 每片数据报的 CTR 计数器是 `(frame_seq << 16) | frag_idx`。`frame_seq` 是
//! u32，一条会话最多能发 2^32 帧；序号用尽后**不能回绕到 0**，否则会与
//! 历史 nonce 复用，AES-256-GCM 的机密性随即失效。因此最后一帧（序号
//! `u32::MAX`）发完后，`send_frame` 会拒绝后续发送并返回
//! [`ChannelError::SequenceExhausted`]；调用方必须重新握手换密钥并调用
//! [`ScreenChannel::reset`] 才能继续。
//!
//! # 发件箱背压
//!
//! 发件箱上限 [`SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS`] 个数据报。超过上限时
//! `send_frame` 直接返回 [`ChannelError::OutboxFull`]，由调用方决定降码率或
//! 丢帧；状态机不会自己丢帧，也不会阻塞等待。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use thiserror::Error;

use super::crypto::{ScreenCryptoError, ScreenKey};
use super::fec::{
    FEC_MAX_TOTAL_SHARDS, FEC_MULTI_BLOCK_MAX_BLOCKS, FEC_MULTI_BLOCK_MAX_RAW_BYTES,
    FEC_MULTI_BLOCK_TOTAL_SHARDS, FecEncoded, FecError, FecFrameSet, FecProfile, encode,
    multi_block_profile, multi_block_profile_for_chunk,
};
use super::keepalive::KeepAliveTimer;
use super::reassembly::{
    AssemblyEvent, FrameReassembler, FrameShards, IngestOutcome, NackRequest, ReassemblyError,
    SCREEN_NACK_LARGE_FRAME_MAX_MISSING, SCREEN_NACK_MAX_MISSING,
};
use super::ring_buffer::{RetransmitRing, RingError};
use super::udp_header::{
    SCREEN_UDP_FLAG_IDR, SCREEN_UDP_FLAG_LAST_FRAG, SCREEN_UDP_FLAG_RETRANSMIT,
    ScreenUdpDatagramType, ScreenUdpHeader,
};

/// 有待重组帧时建议的事件循环轮询间隔，单位微秒（5 ms）。
///
/// 重组层只在 `poll` 被调用时才会产出 30 ms 解码时限事件，状态机无法预知
/// 每个帧的 `first_seen_us`，因此用固定刻度兜底：5 ms 的误差相对 30 ms
/// 时限可以忽略，又不会让事件循环空转得太频繁。
pub const SCREEN_CHANNEL_POLL_TICK_US: u64 = 5_000;

/// 发件箱最多积压的数据报数量。
///
/// 多 FEC 块大帧最多 16 块 × 255 片 = 4080 个数据报，这里留出 2064 个
/// 控制包/小帧余量，取 6144；覆盖一次最大约 4.3 MiB 的 IDR 突发及节流
/// 发送期间继续入队的若干 P 帧。
pub const SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS: usize = 6144;

/// NACK 载荷固定头长度：`round` + `count` 各 1 字节。
pub const SCREEN_NACK_PAYLOAD_HEADER_LEN: usize = 2;

/// NACK 载荷里单个分片下标的长度，单位字节（u16 大端）。
pub const SCREEN_NACK_ENTRY_LEN: usize = 2;

/// 已交付帧序号的记忆容量。
///
/// 收齐后迟到的校验片会在重组层重新开出一个「幻影帧」，200 ms 后必然触发
/// 一次丢弃。记住最近交付过的序号即可把这类假丢帧过滤掉；32 帧按 30 fps
/// 折算约 1 秒，远大于 200 ms 窗口。
pub const SCREEN_CHANNEL_COMPLETED_MEMORY: usize = 32;

/// 每个在途帧的旁路备注上限。
///
/// 与重组层 `SCREEN_REASSEMBLY_MAX_PENDING_FRAMES`（8）同一量级，留四倍余量
/// 吸收迟到帧和幻影帧。
pub const SCREEN_CHANNEL_MAX_FRAME_NOTES: usize = 32;

/// IDR 请求的最小重发间隔，单位微秒（1 个 RTT = 200 ms）。
///
/// 公网实测 RTT 常在 60–200 ms 之间波动，取 200 ms 作为最坏情况的一个
/// 来回：追问得比这更快，只会让多个请求同时压在链路上，等真正到达时
/// 目标帧早就过期。文档 §4.4 第 3 条把「1 RTT 退避」定义为 200 ms。
pub const SCREEN_IDR_REQUEST_BACKOFF_US: u64 = 200_000;

/// 连续 IDR 请求的次数上限。
///
/// 3 次仍收不到关键帧，说明链路带宽或抖动已经超出当前编码档位的承载力，
/// 继续追问没有意义；上层应按文档 §4.4 降码率 / 降分辨率。
pub const SCREEN_IDR_REQUEST_MAX_ATTEMPTS: u32 = 3;

/// IDR 请求载荷长度，单位字节：一个 4 字节大端的 `last_idr_seq`。
pub const SCREEN_IDR_REQUEST_PAYLOAD_LEN: usize = 4;

/// 「从未请求过 IDR」的哨兵值，写在载荷的 `last_idr_seq` 字段里。
///
/// 选 `u32::MAX` 而不是 0：帧序号从 0 开始，0 是合法序号，拿它当哨兵会让
/// 对端误以为「上次请求的是第 0 帧」。
pub const SCREEN_IDR_REQUEST_NO_LAST_SEQ: u32 = u32::MAX;

/// 通道侧错误。
///
/// 全部属于「本次数据报或本次发送不可用」，拿到错误应当记日志并继续跑，
/// 不要让编码线程或收包线程退出。
#[derive(Debug, Error)]
pub enum ChannelError {
    /// 包头解析或载荷解密失败。
    #[error("screen crypto: {0}")]
    Crypto(ScreenCryptoError),
    /// FEC 编码或解码失败。
    #[error("screen fec: {0}")]
    Fec(FecError),
    /// 分片重组拒绝。
    #[error("screen reassembly: {0}")]
    Reassembly(ReassemblyError),
    /// 重传环形缓冲拒绝。
    #[error("screen retransmit ring: {0}")]
    Ring(RingError),
    /// 数据报的 agent_id 与本通道不一致。
    #[error("agent id mismatch: expected {expected}, got {got}")]
    AgentMismatch {
        /// 本通道绑定的 agent_id。
        expected: u32,
        /// 数据报头里声明的 agent_id。
        got: u32,
    },
    /// NACK 载荷长度或计数字段不合法。
    #[error("malformed nack payload: {reason}")]
    MalformedNack {
        /// 具体原因，用于日志。
        reason: &'static str,
    },
    /// 发件箱积压超过上限。
    #[error("screen send queue full: {queued} queued, {incoming} incoming")]
    OutboxFull {
        /// 当前已积压的数据报数量。
        queued: usize,
        /// 本次希望追加的数据报数量。
        incoming: usize,
    },
    /// 分片数无法用 u16 表示。
    #[error("shard count {count} does not fit in u16")]
    ShardCountOverflow {
        /// FEC 编码产出的分片数。
        count: usize,
    },
    /// 本方向帧序号已用尽 u32 空间，必须重新握手换密钥才能继续发送。
    ///
    /// nonce 由 `(frame_seq << 16) | frag_idx` 组成，序号回绕会与历史 nonce
    /// 复用并破坏 AES-256-GCM 机密性，因此这里宁可停发并向上报错。
    #[error("screen send sequence exhausted; rekey required before sending more frames")]
    SequenceExhausted,
}

/// 状态机产出的对外事件。
///
/// 不对外提供 `PartialEq` / `Clone`：内存的 [`ChannelError`] 包含底层 AES
/// 错误，底层类型未实现相等比较与克隆；测试用 `matches!` 按分支断言即可。
#[derive(Debug)]
pub enum ChannelAction {
    /// 成功还原出一帧原始画面数据。
    Frame {
        /// 帧序号。
        frame_seq: u32,
        /// 是否为关键帧。
        is_idr: bool,
        /// 发送端编码器是否为硬件编码；老发送端未携带该标记时为 `None`。
        encoder_hardware: Option<bool>,
        /// 原始帧字节（FEC 解码后已裁掉填充）。
        bytes: Vec<u8>,
    },
    /// 一帧在 200 ms 窗口内没能还原，编码侧需要靠下一帧 IDR 恢复画面。
    FrameDropped {
        /// 被丢弃的帧序号。
        frame_seq: u32,
        /// 丢弃时仍缺多少片。
        missing: usize,
    },
    /// 对端请求关键帧。
    IdrRequested {
        /// 建议使用的下一帧序号，方便调用方对齐日志。
        suggested_seq: u32,
    },
    /// 对端已静默超过判死阈值。
    PeerDead,
    /// 协议层可恢复错误，建议记日志但不终止会话。
    ProtocolError {
        /// 具体错误。
        error: ChannelError,
    },
}

/// 通道运行统计，全部为会话内累计值。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChannelStats {
    /// 成功发出并进入发件箱的数据报数量。
    pub datagrams_sent: u64,
    /// 通过校验并解密的入站数据报数量。
    pub datagrams_received: u64,
    /// 被丢弃的入站数据报数量（解密失败、agent_id 不符、迟到重片等）。
    pub datagrams_rejected: u64,
    /// 成功发送的帧数量。
    pub frames_sent: u64,
    /// 成功交付给上层的帧数量（含 FEC 救回的帧）。
    pub frames_delivered: u64,
    /// 判定丢失的帧数量。
    pub frames_dropped: u64,
    /// 靠 FEC 校验片救回的帧数量。
    pub fec_recoveries: u64,
    /// 发出的 NACK 报文数量。
    pub nacks_sent: u64,
    /// 按 NACK 请求重发的分片数量。
    pub retransmits_sent: u64,
    /// 收到的 IDR 请求数量。
    pub idr_requests_received: u64,
    /// 本端发出的 IDR 请求数量（去重或退避被拦下的不计）。
    pub idr_requests_sent: u64,
}

/// 单个在途帧的旁路备注。
///
/// 服务四件事：丢失采样只采一次；交付过的帧不再重复交付；记住发送端
/// 写在 flags 里的校验片数量，供 FEC 解码还原动态扩片后的 `k`；记住多块
/// 大帧尾块的变长档位（旧发送端为空则按固定 255 片/块兼容处理）。
#[derive(Debug, Clone, Copy)]
struct FrameNote {
    /// 该帧声明的分片总数，用于丢失率采样。
    shard_cnt: u16,
    /// 该帧线上携带的校验片数量（FEC 的 `m`）。
    ///
    /// 0 表示发送端是旧版本，没写 flags bit3..7；此时解码只能按
    /// `frag_cnt` 反查固定的四组参数。动态扩片帧一律 > 0。
    parity: u8,
    /// 多 FEC 块尾块档位；`None` 表示旧发送端固定 255 片/块。
    multi_block_tail: Option<FecProfile>,
    /// 该帧声明的编码器后端（硬编 / 软编 / 未知）。
    encoder_hardware: Option<bool>,
    /// 本帧是否已经贡献过一次丢失率样本。
    loss_sampled: bool,
}

impl FrameNote {
    /// 新建备注。
    const fn new(
        shard_cnt: u16,
        parity: u8,
        multi_block_tail: Option<FecProfile>,
        encoder_hardware: Option<bool>,
    ) -> Self {
        Self { shard_cnt, parity, multi_block_tail, encoder_hardware, loss_sampled: false }
    }
}

/// 屏幕 UDP 通道状态机。
///
/// 一个 `ScreenChannel` 对应一条「agent ↔ 观看端」的单向推流会话；反向控制
/// 走 TCP 注入通道，不经过本结构。
#[derive(Debug)]
pub struct ScreenChannel {
    /// 本会话所属 agent 的编号，用于过滤串话数据报。
    agent_id: u32,
    /// 由会话密钥派生的屏幕专用密钥。
    key: ScreenKey,
    /// 入站分片重组表。
    reassembler: FrameReassembler,
    /// 最近若干帧的已封装数据报，供 NACK 重传。
    ring: RetransmitRing,
    /// 基于丢失率的 FEC 参数自适应器。
    adaptor: super::fec::FecAdaptor,
    /// 双向保活计时器。
    keepalive: KeepAliveTimer,
    /// 下一帧将使用的序号；会话内单调递增。
    ///
    /// 发完 `u32::MAX` 后本字段保持 `u32::MAX`，由
    /// [`Self::send_seq_exhausted`] 标记不可再发，避免回绕复用 nonce。
    next_send_seq: u32,
    /// 本方向帧序号是否已用尽。
    ///
    /// 最后一帧使用 `u32::MAX` 后置位；只有重新握手换密钥并调用
    /// [`Self::reset`] 才能清零。
    send_seq_exhausted: bool,
    /// 待发出的数据报。
    outbox: VecDeque<Vec<u8>>,
    /// 在途帧的旁路备注。
    notes: BTreeMap<u32, FrameNote>,
    /// 已交付帧序号，用于过滤幻影帧的重复交付与假丢帧。
    completed: BTreeSet<u32>,
    /// 是否已经上报过 `PeerDead`，避免每个 poll 重复上报。
    peer_dead_reported: bool,
    /// 上一次成功发出 IDR 请求时请求的帧序号；`None` 表示本会话还没请求过。
    last_idr_seq: Option<u32>,
    /// 本会话连续成功发出的 IDR 请求次数，用于上限与上层降级判定。
    idr_request_count: u32,
    /// 下一次允许发出 IDR 请求的最早时刻，单位微秒；0 表示无限制。
    next_idr_allowed_us: u64,
    /// 累计统计。
    stats: ChannelStats,
}

impl ScreenChannel {
    /// 创建一条通道。
    ///
    /// `session_key` 必须是与对端共享的 32 字节会话密钥；`now_us` 是单调
    /// 时钟读数，用作保活计时起点。
    pub fn new(agent_id: u32, session_key: &[u8], now_us: u64) -> Result<Self, ChannelError> {
        let key = ScreenKey::derive(session_key, agent_id).map_err(ChannelError::Crypto)?;
        Ok(Self {
            agent_id,
            key,
            reassembler: FrameReassembler::new(),
            ring: RetransmitRing::default(),
            adaptor: super::fec::FecAdaptor::new(),
            keepalive: KeepAliveTimer::new(now_us),
            next_send_seq: 0,
            send_seq_exhausted: false,
            outbox: VecDeque::new(),
            notes: BTreeMap::new(),
            completed: BTreeSet::new(),
            peer_dead_reported: false,
            last_idr_seq: None,
            idr_request_count: 0,
            next_idr_allowed_us: 0,
            stats: ChannelStats::default(),
        })
    }

    /// 本通道绑定的 agent 编号。
    pub fn agent_id(&self) -> u32 {
        self.agent_id
    }

    /// 下一帧将使用的序号。
    ///
    /// 序号耗尽后本方法仍返回 `u32::MAX`，此时 `send_frame` 会拒绝发送。
    pub fn next_send_seq(&self) -> u32 {
        self.next_send_seq
    }

    /// 当前统计快照。
    pub fn stats(&self) -> ChannelStats {
        self.stats
    }

    /// 当前仍在重组中的帧数量。
    pub fn pending_frames(&self) -> usize {
        self.reassembler.pending_frames()
    }

    /// 当前待发出的数据报数量，单位个。
    ///
    /// 供发端做「编码前背压」判断：积压越深，说明链路越跟不上采集速度。
    /// 本方法只读，不会触发任何状态推进；发件箱清空依赖 [`Self::poll_outgoing`]。
    pub fn outbox_len(&self) -> usize {
        self.outbox.len()
    }

    /// 清空会话状态，保留累计统计。
    ///
    /// 用于重连或重新握手：帧序号回到 0，重组表、重传缓冲、发件箱全部清空。
    ///
    /// 注意：序号清零会让 nonce 空间从头开始，调用方必须保证本次 reset 之前
    /// 已经换过新密钥（重新握手），否则旧密文与新密文会复用同一批 nonce。
    pub fn reset(&mut self, now_us: u64) {
        self.reassembler.reset();
        self.ring.clear();
        self.adaptor = super::fec::FecAdaptor::new();
        self.keepalive = KeepAliveTimer::new(now_us);
        self.next_send_seq = 0;
        self.send_seq_exhausted = false;
        self.outbox.clear();
        self.notes.clear();
        self.completed.clear();
        self.peer_dead_reported = false;
        self.reset_idr_request_state();
    }

    /// 清除 IDR 请求的去重、次数与退避门控，不动重组表与重传缓冲。
    ///
    /// 只收帧、不发送视频帧的对端（teamserver）`next_send_seq` 恒为 0，
    /// 同帧去重会让第二次丢帧永远发不出关键帧请求。此前调用方用完整
    /// `reset` 绕过去重，却把在途重组帧与重传缓冲一起清空；在 200ms RTT
    /// 链路上一次丢帧会连带扫掉十余帧在途分片，触发丢帧级联。丢帧恢复
    /// 只应重置请求门控，不应重置整条通道。
    pub fn reset_idr_request_state(&mut self) {
        self.last_idr_seq = None;
        self.idr_request_count = 0;
        self.next_idr_allowed_us = 0;
    }

    /// 编码并入队一帧，返回该帧使用的序号。
    ///
    /// 关键帧的每一片都会带 IDR 标志；整帧总末片带 LAST_FRAG 标志；首发不带宽
    /// 重传标志。超过单 FEC 块上限的大帧会按固定 255 片/块拆分，但 UDP 头的
    /// frame_seq 与全局 frag_idx 仍保持单帧语义。成功的帧会同时写入重传环形
    /// 缓冲，供对端 NACK 时重发。
    pub fn send_frame(
        &mut self,
        frame: &[u8],
        is_idr: bool,
        now_us: u64,
    ) -> Result<u32, ChannelError> {
        self.send_frame_with_encoder(frame, is_idr, None, now_us)
    }

    /// 把一帧编码成一个或多个 FEC 块。
    ///
    /// - 原始帧不超过 [`FEC_MULTI_BLOCK_MAX_RAW_BYTES`]：沿用动态扩片单块，
    ///   与旧协议完全一致；
    /// - 更大的帧：前 n-1 块按 224+31=255 片切分，最后一块按实际长度用
    ///   [`multi_block_profile_for_chunk`] 变长档位（小尾块不再补满 255 包），
    ///   每块独立带帧长前缀，接收端按 UDP 头 `reserved2` 描述的尾块档位
    ///   分块解码后顺序拼接。
    fn encode_frame_blocks(
        &self,
        is_idr: bool,
        frame: &[u8],
    ) -> Result<Vec<FecEncoded>, ChannelError> {
        if frame.len() <= FEC_MULTI_BLOCK_MAX_RAW_BYTES {
            let profile = self.adaptor.profile_for_frame(is_idr, frame.len());
            return Ok(vec![encode(profile, frame).map_err(ChannelError::Fec)?]);
        }
        let blocks = frame.len().div_ceil(FEC_MULTI_BLOCK_MAX_RAW_BYTES);
        if blocks > FEC_MULTI_BLOCK_MAX_BLOCKS
            || blocks.saturating_mul(FEC_MULTI_BLOCK_TOTAL_SHARDS)
                > crate::screen::reassembly::SCREEN_REASSEMBLY_MAX_SHARDS
        {
            return Err(ChannelError::Fec(FecError::FrameTooManyBlocks {
                frame_len: frame.len(),
                blocks,
                max_blocks: FEC_MULTI_BLOCK_MAX_BLOCKS,
            }));
        }
        let mut encoded = Vec::with_capacity(blocks);
        for chunk in frame.chunks(FEC_MULTI_BLOCK_MAX_RAW_BYTES) {
            let profile = multi_block_profile_for_chunk(chunk.len());
            encoded.push(encode(profile, chunk).map_err(ChannelError::Fec)?);
        }
        Ok(encoded)
    }

    /// 编码并入队一帧，同时在 UDP 头扩展位里附带编码器硬/软编标记。
    pub fn send_frame_with_encoder(
        &mut self,
        frame: &[u8],
        is_idr: bool,
        encoder_hardware: Option<bool>,
        now_us: u64,
    ) -> Result<u32, ChannelError> {
        // 序号耗尽后 nonce 空间已经用完，继续发送必然复用旧 nonce；这里
        // 先于任何编码动作拒绝，且不占用发件箱容量。
        if self.send_seq_exhausted {
            return Err(ChannelError::SequenceExhausted);
        }

        if self.outbox.len() >= SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS {
            return Err(ChannelError::OutboxFull { queued: self.outbox.len(), incoming: 1 });
        }

        // 小帧走单块动态扩片；超过单块上限的大帧拆成固定 255 片/块的多个
        // FEC 块，块内独立编解码，UDP 头里用全局 frag_idx/frag_cnt 保持
        // CTR nonce 唯一且复用同一套重组 / NACK 流程。
        let encoded_blocks = self.encode_frame_blocks(is_idr, frame)?;
        let total_shards: usize = encoded_blocks.iter().map(|block| block.shards.len()).sum();
        let frag_cnt = u16::try_from(total_shards)
            .map_err(|_| ChannelError::ShardCountOverflow { count: total_shards })?;

        if self.outbox.len() + total_shards > SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS {
            return Err(ChannelError::OutboxFull {
                queued: self.outbox.len(),
                incoming: total_shards,
            });
        }

        let frame_seq = self.next_send_seq;
        let multi_block_tail = (encoded_blocks.len() > 1).then(|| {
            encoded_blocks.last().map(|block| block.profile).unwrap_or_else(multi_block_profile)
        });
        let mut datagrams = Vec::with_capacity(total_shards);
        let mut global_index = 0usize;
        for block in &encoded_blocks {
            // `FecProfile` 的 m 最大 31，一定放得进 u8；转换失败只可能是
            // 未来有人放宽了档位而上限常量没跟上，此时写 0 让对端走旧档位
            // 反查，属于可观测的降级而不是发错参数。
            let parity = u8::try_from(block.profile.parity_shards).unwrap_or(0);
            for shard in &block.shards {
                let frag_idx = u16::try_from(global_index)
                    .map_err(|_| ChannelError::ShardCountOverflow { count: global_index })?;
                let mut flags = 0u8;
                if is_idr {
                    flags |= SCREEN_UDP_FLAG_IDR;
                }
                if global_index + 1 == total_shards {
                    flags |= SCREEN_UDP_FLAG_LAST_FRAG;
                }
                let mut header = ScreenUdpHeader::new(
                    ScreenUdpDatagramType::Data,
                    flags,
                    self.agent_id,
                    frame_seq,
                    frag_idx,
                    frag_cnt,
                )
                .with_parity(parity)
                .with_encoder_hardware(encoder_hardware);
                if let Some(tail) = multi_block_tail {
                    header = header.with_multi_block_tail(
                        u8::try_from(tail.data_shards).unwrap_or(0),
                        u8::try_from(tail.parity_shards).unwrap_or(0),
                    );
                }
                let datagram = self.key.seal(&header, shard).map_err(ChannelError::Crypto)?;
                datagrams.push(datagram);
                global_index += 1;
            }
        }
        debug_assert_eq!(global_index, total_shards);

        // 环形缓冲要求帧序号严格连续；record 成功后才推进序号，编码失败时
        // 序号保持不变，重试不会在缓冲里留下空洞。
        self.ring.record(frame_seq, datagrams.clone()).map_err(ChannelError::Ring)?;
        // 只有 `frame_seq == u32::MAX` 时 checked_add 才会返回 None：这是
        // 本方向最后一帧，序号保持在 u32::MAX 并置位耗尽标记，下一次调用
        // 直接返回 SequenceExhausted，绝不回绕到 0 复用 nonce。
        match frame_seq.checked_add(1) {
            Some(next_seq) => self.next_send_seq = next_seq,
            None => self.send_seq_exhausted = true,
        }
        self.stats.datagrams_sent += datagrams.len() as u64;
        self.stats.frames_sent += 1;
        self.outbox.extend(datagrams);
        self.keepalive.on_send(now_us);
        Ok(frame_seq)
    }

    /// 处理一个入站数据报，返回需要上层关注的事件。
    ///
    /// 解密失败、agent_id 不符、迟到重片等一律静默计数丢弃：公网 UDP 上
    /// 对端会持续重发，为每个坏包产出一个事件只会放大日志。
    pub fn on_datagram(&mut self, bytes: &[u8], now_us: u64) -> Vec<ChannelAction> {
        let mut actions = Vec::new();

        let (header, payload) = match self.key.open(bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.stats.datagrams_rejected += 1;
                return actions;
            }
        };
        if header.agent_id != self.agent_id {
            self.stats.datagrams_rejected += 1;
            return actions;
        }

        self.stats.datagrams_received += 1;
        self.keepalive.on_received(now_us);
        self.peer_dead_reported = false;

        match header.datagram_type {
            ScreenUdpDatagramType::Data => {
                // 已交付帧的迟到校验片会重新开表，直接挡掉。
                if self.completed.contains(&header.frame_seq) {
                    self.stats.datagrams_rejected += 1;
                    return actions;
                }
                self.prune_notes();
                let multi_block_tail =
                    header.multi_block_tail_profile().map(|(data, parity)| FecProfile {
                        data_shards: usize::from(data),
                        parity_shards: usize::from(parity),
                    });
                self.notes
                    .entry(header.frame_seq)
                    .and_modify(|note| {
                        // 采样兜底可能先写了 parity=0；后续数据报带着真实 m
                        // 到达时补上，动态扩片帧仍按线上参数解码。
                        if note.parity == 0 {
                            note.parity = header.parity();
                        }
                        if note.multi_block_tail.is_none() {
                            note.multi_block_tail = multi_block_tail;
                        }
                        if note.encoder_hardware.is_none() {
                            note.encoder_hardware = header.encoder_hardware();
                        }
                        note.shard_cnt = header.frag_cnt;
                    })
                    .or_insert(FrameNote::new(
                        header.frag_cnt,
                        header.parity(),
                        multi_block_tail,
                        header.encoder_hardware(),
                    ));

                let outcome = self.reassembler.ingest(
                    header.frame_seq,
                    header.frag_idx,
                    header.frag_cnt,
                    header.is_idr(),
                    &payload,
                    now_us,
                );
                match outcome {
                    IngestOutcome::Accepted | IngestOutcome::Duplicate => {}
                    IngestOutcome::Complete(shards) => {
                        self.handle_complete(shards, &mut actions);
                    }
                    IngestOutcome::RetryDeadline(shards) => {
                        // 首轮 FEC 失败后又在窗口内补到新片，缺口缩小就
                        // 立刻重试解码；成功则按已交付帧标记，200 ms 后
                        // 不再误报丢帧。
                        self.handle_deadline(shards, &mut actions);
                    }
                    IngestOutcome::Rejected(error) => {
                        self.stats.datagrams_rejected += 1;
                        // 迟到旧片在 200ms RTT / 抖动链路上很常见，属于
                        // 可预期的丢包尾音；静默计数，避免逐片 WARN 刷屏。
                        if !matches!(error, ReassemblyError::StaleFrame { .. }) {
                            actions.push(ChannelAction::ProtocolError {
                                error: ChannelError::Reassembly(error),
                            });
                        }
                    }
                }
            }
            ScreenUdpDatagramType::Nack => {
                self.handle_nack(&header, &payload, now_us);
            }
            ScreenUdpDatagramType::IdrRequest => {
                // 载荷里的 `last_idr_seq` 只用于日志排障，当前实现不据此
                // 做任何决策：编码侧拿到事件后自己决定何时编关键帧。
                self.stats.idr_requests_received += 1;
                actions.push(ChannelAction::IdrRequested { suggested_seq: self.next_send_seq });
            }
            ScreenUdpDatagramType::KeepAlive => {}
        }

        actions
    }

    /// 推进时钟：处理重组超时、生成 NACK、补发心跳、检查判死。
    ///
    /// 建议在事件循环里每 [`SCREEN_CHANNEL_POLL_TICK_US`] 调用一次；有帧在
    /// 重组时更不能省，否则 30 ms 的 FEC 解码时机和 200 ms 的丢弃窗口都会
    /// 被拖后。
    pub fn poll(&mut self, now_us: u64) -> Vec<ChannelAction> {
        let mut actions = Vec::new();

        for event in self.reassembler.poll(now_us) {
            match event {
                AssemblyEvent::Deadline(shards) => {
                    self.handle_deadline(shards, &mut actions);
                }
                AssemblyEvent::Dropped { frame_seq, missing } => {
                    self.handle_dropped(frame_seq, missing, &mut actions);
                }
            }
        }

        // 重组层不知道哪些帧已经交付过，NACK 请求在这里过滤。
        // 大帧按更宽的单次点名数和两轮补片处理，小帧维持原有 64 片/1 轮。
        let requests = self
            .reassembler
            .nack_hints_with_limits(SCREEN_NACK_MAX_MISSING, SCREEN_NACK_LARGE_FRAME_MAX_MISSING);
        for request in requests {
            if self.completed.contains(&request.frame_seq) {
                continue;
            }
            if let Ok(datagram) = self.build_nack(&request) {
                self.outbox.push_back(datagram);
                self.stats.nacks_sent += 1;
                self.keepalive.on_send(now_us);
            }
        }

        if self.keepalive.should_send(now_us)
            && let Ok(datagram) = self.build_keepalive()
        {
            self.outbox.push_back(datagram);
            self.keepalive.on_send(now_us);
        }

        if !self.keepalive.peer_alive(now_us) && !self.peer_dead_reported {
            self.peer_dead_reported = true;
            actions.push(ChannelAction::PeerDead);
        }

        actions
    }

    /// 取走当前全部待发数据报。
    pub fn poll_outgoing(&mut self) -> Vec<Vec<u8>> {
        self.outbox.drain(..).collect()
    }

    /// 最多取走 `max` 个待发数据报，供上层对大关键帧突发做节流发送。
    pub fn poll_outgoing_up_to(&mut self, max: usize) -> Vec<Vec<u8>> {
        let count = max.min(self.outbox.len());
        self.outbox.drain(..count).collect()
    }

    /// 弹出队首待发数据报；没有待发数据时返回 `None`。
    ///
    /// 热路径逐包发送时使用本方法，避免像 [`Self::poll_outgoing_up_to`] 那样
    /// 每拍先收集成临时 `Vec` 再逐个消费。
    pub fn pop_outgoing(&mut self) -> Option<Vec<u8>> {
        self.outbox.pop_front()
    }

    /// 距离下一次必须调用 `poll` 的建议时刻。
    ///
    /// 取「下一次心跳」与「重组轮询刻度」的较小值；`now_us + 5ms` 只是保守
    /// 上限，不会早于真实的 30 ms 帧时限。
    pub fn next_deadline_us(&self, now_us: u64) -> Option<u64> {
        let mut wait_us = self.keepalive.time_until_next_send(now_us);
        if self.reassembler.pending_frames() > 0 {
            wait_us = wait_us.min(SCREEN_CHANNEL_POLL_TICK_US);
        }
        Some(now_us.saturating_add(wait_us))
    }

    /// 处理一帧在重组层收齐。
    fn handle_complete(&mut self, shards: FrameShards, actions: &mut Vec<ChannelAction>) {
        let missing = shards.missing_count();
        // 解码依赖 note 里的动态 parity；采样在 note 缺失时会重建条目并写
        // parity=0，所以必须先解码，最后才删 note。
        // 先解码再删 note：动态扩片帧的 `m` 只存在 note 里，删早了就只能
        // 按固定档位反查，170 片的帧会直接解不出来。
        let encoder_hardware =
            self.notes.get(&shards.frame_seq).and_then(|note| note.encoder_hardware);
        let decoded = self.decode_shards(&shards);
        self.sample_loss(shards.frame_seq, shards.shard_cnt, missing);
        self.notes.remove(&shards.frame_seq);

        match decoded {
            Ok(bytes) => {
                self.mark_completed(shards.frame_seq);
                self.stats.frames_delivered += 1;
                actions.push(ChannelAction::Frame {
                    frame_seq: shards.frame_seq,
                    is_idr: shards.is_idr,
                    encoder_hardware,
                    bytes,
                });
            }
            Err(_) => {
                self.stats.frames_dropped += 1;
                actions.push(ChannelAction::FrameDropped { frame_seq: shards.frame_seq, missing });
            }
        }
    }

    /// 处理重组层 30 ms 解码时限：先试 FEC，失败再等 NACK。
    fn handle_deadline(&mut self, shards: FrameShards, actions: &mut Vec<ChannelAction>) {
        // 幻影帧（收齐后迟到校验片重新开表）不再尝试解码，也不能污染
        // 丢失率采样：它缺的是「已经交付过」的片，不是真丢包。
        if self.completed.contains(&shards.frame_seq) {
            return;
        }

        let missing = shards.missing_count();
        let encoder_hardware =
            self.notes.get(&shards.frame_seq).and_then(|note| note.encoder_hardware);
        // 与 handle_complete 同理：先解码后采样，避免采样重建 note 抹掉 parity。
        let decoded = self.decode_shards(&shards);
        self.sample_loss(shards.frame_seq, shards.shard_cnt, missing);

        if let Ok(bytes) = decoded {
            let recovered_data = self.missing_data_shards(&shards);
            self.notes.remove(&shards.frame_seq);
            self.mark_completed(shards.frame_seq);
            self.stats.frames_delivered += 1;
            // 只有真的丢了数据片、靠校验片补回来的才算 FEC 救回；
            // 单纯丢了校验片时数据本来就齐全，不计入救回率。
            if recovered_data > 0 {
                self.stats.fec_recoveries += 1;
            }
            actions.push(ChannelAction::Frame {
                frame_seq: shards.frame_seq,
                is_idr: shards.is_idr,
                encoder_hardware,
                bytes,
            });
        }
        // 解码失败不产出事件：帧仍留在重组表里，等 NACK 补片后再由
        // `Complete` 路径交付；200 ms 还没救回来才走 Dropped。
    }

    /// 处理一帧超过丢弃窗口。
    fn handle_dropped(&mut self, frame_seq: u32, missing: usize, actions: &mut Vec<ChannelAction>) {
        self.notes.remove(&frame_seq);
        if self.completed.remove(&frame_seq) {
            // 已交付帧的幻影条目，静默清掉。
            return;
        }
        self.stats.frames_dropped += 1;
        actions.push(ChannelAction::FrameDropped { frame_seq, missing });
    }

    /// 处理对端 NACK：从环形缓冲取原包，解密后改重传标志位再重新封装。
    ///
    /// AEAD 把头也纳入认证范围，不能像 CTR 时代那样直接原地翻 flags 位：
    /// 必须解开旧包、改头、重封，接收端才能通过认证。
    fn handle_nack(&mut self, header: &ScreenUdpHeader, payload: &[u8], now_us: u64) {
        let (_round, missing) = match parse_nack(payload) {
            Some(parsed) => parsed,
            None => {
                self.stats.datagrams_rejected += 1;
                return;
            }
        };

        let mut queued = 0usize;
        for frag_idx in missing {
            let Some(stored) = self.ring.datagram(header.frame_seq, usize::from(frag_idx)) else {
                // 请求的帧已经滑出重传窗口，放弃这一片；对端最终会走 IDR。
                continue;
            };
            let Ok((mut stored_header, stored_payload)) = self.key.open(stored) else {
                self.stats.datagrams_rejected += 1;
                continue;
            };
            stored_header.flags |= SCREEN_UDP_FLAG_RETRANSMIT;
            let Ok(datagram) = self.key.seal(&stored_header, &stored_payload) else {
                continue;
            };
            self.outbox.push_back(datagram);
            queued += 1;
        }

        if queued > 0 {
            self.stats.retransmits_sent += queued as u64;
            self.keepalive.on_send(now_us);
        }
    }

    /// 还原一帧的 FEC 参数：优先用线上 parity，缺失时回退固定档位表。
    ///
    /// 动态扩片后总片数不再是 13 / 14 / 125 / 135 之一，无法单靠
    /// `frag_cnt` 反查；flags bit3..7 的 `m` 是唯一可靠来源。
    /// `parity == 0` 表示发送端是旧版本，继续走 [`Self::profile_for`]。
    fn profile_of_frame(&self, shards: &FrameShards) -> Option<FecProfile> {
        let parity = self.notes.get(&shards.frame_seq).map(|note| note.parity).unwrap_or(0);
        let total = usize::from(shards.shard_cnt);
        let parity = usize::from(parity);
        // 防御坏包：m 必须小于总片数，否则 k 会下溢；m 为 0 时走旧档位。
        if parity > 0 && parity < total {
            return Some(FecProfile { data_shards: total - parity, parity_shards: parity });
        }
        Self::profile_for(shards.is_idr, shards.shard_cnt)
    }

    /// 按分片数反查固定档位参数。
    ///
    /// 四组参数的总片数互不相同（13 / 14 / 125 / 135），因此可以无歧义
    /// 还原。该函数只服务旧发送端与 `parity == 0` 的兜底路径。
    fn profile_for(is_idr: bool, shard_cnt: u16) -> Option<FecProfile> {
        for aggressive in [false, true] {
            let profile = FecProfile::select(is_idr, aggressive);
            if profile.total_shards() == usize::from(shard_cnt) {
                return Some(profile);
            }
        }
        None
    }

    /// 计算多 FEC 块大帧的块布局：(起始下标, 结束下标, 档位)。
    ///
    /// `tail` 为 `Some` 时按新协议变长尾块切分；为 `None` 时按旧协议
    /// 固定 255 片/块兼容处理（要求总片数是 255 的整数倍）。
    fn multi_block_layout(
        total: usize,
        tail: Option<FecProfile>,
    ) -> Result<Vec<(usize, usize, FecProfile)>, FecError> {
        let fixed = multi_block_profile();
        let tail = tail.unwrap_or(fixed);
        tail.validate()?;
        let tail_total = tail.total_shards();
        if total <= tail_total {
            return Err(FecError::InvalidMultiBlockShardCount { shard_cnt: total });
        }
        let full_bytes = total - tail_total;
        if !full_bytes.is_multiple_of(FEC_MULTI_BLOCK_TOTAL_SHARDS) {
            return Err(FecError::InvalidMultiBlockShardCount { shard_cnt: total });
        }
        let full_blocks = full_bytes / FEC_MULTI_BLOCK_TOTAL_SHARDS;
        if full_blocks.saturating_add(1) > FEC_MULTI_BLOCK_MAX_BLOCKS {
            return Err(FecError::FrameTooManyBlocks {
                frame_len: total,
                blocks: full_blocks.saturating_add(1),
                max_blocks: FEC_MULTI_BLOCK_MAX_BLOCKS,
            });
        }
        let mut layout = Vec::with_capacity(full_blocks + 1);
        for index in 0..full_blocks {
            let start = index * FEC_MULTI_BLOCK_TOTAL_SHARDS;
            layout.push((start, start + FEC_MULTI_BLOCK_TOTAL_SHARDS, fixed));
        }
        layout.push((full_bytes, total, tail));
        Ok(layout)
    }

    /// 统计缺失的**数据片**数量。
    ///
    /// 校验片缺失不影响解码，不能算作 FEC 救回；只有数据片缺失后靠
    /// 校验片补出来，才是真正意义上的「救回一帧」。多块大帧逐块累加。
    fn missing_data_shards(&self, shards: &FrameShards) -> usize {
        let total = shards.shards.len();
        if total > FEC_MAX_TOTAL_SHARDS {
            let tail = self.notes.get(&shards.frame_seq).and_then(|note| note.multi_block_tail);
            let Ok(layout) = Self::multi_block_layout(total, tail) else {
                return 0;
            };
            return layout
                .iter()
                .map(|&(start, end, profile)| {
                    shards.shards[start..end]
                        .iter()
                        .take(profile.data_shards)
                        .filter(|slot| slot.is_none())
                        .count()
                })
                .sum();
        }
        let Some(profile) = self.profile_of_frame(shards) else {
            return 0;
        };
        shards.shards.iter().take(profile.data_shards).filter(|slot| slot.is_none()).count()
    }

    /// 把重组出的分片集合交给 FEC 解码。
    ///
    /// 多块大帧按 [`Self::multi_block_layout`] 逐块解码后拼接；旧发送端
    /// `reserved2 == 0` 时回退固定 255 片/块，新发送端按变长尾块描述解码。
    fn decode_shards(&self, shards: &FrameShards) -> Result<Vec<u8>, ChannelError> {
        let total = shards.shards.len();
        if total > FEC_MAX_TOTAL_SHARDS {
            let tail = self.notes.get(&shards.frame_seq).and_then(|note| note.multi_block_tail);
            let layout = Self::multi_block_layout(total, tail).map_err(ChannelError::Fec)?;
            let mut bytes = Vec::new();
            for (start, end, profile) in layout {
                let set = FecFrameSet::from_shards(profile, shards.shards[start..end].to_vec())
                    .map_err(ChannelError::Fec)?;
                bytes.extend_from_slice(&set.decode().map_err(ChannelError::Fec)?);
            }
            return Ok(bytes);
        }
        let profile = self.profile_of_frame(shards).ok_or(ChannelError::Fec(
            FecError::ShardCountMismatch { expected: usize::from(shards.shard_cnt), got: total },
        ))?;
        let set =
            FecFrameSet::from_shards(profile, shards.shards.clone()).map_err(ChannelError::Fec)?;
        set.decode().map_err(ChannelError::Fec)
    }

    /// 记录一次丢失率样本，同一帧只采一次。
    fn sample_loss(&mut self, frame_seq: u32, shard_cnt: u16, missing: usize) {
        let already_sampled =
            self.notes.get(&frame_seq).map(|note| note.loss_sampled).unwrap_or(false);
        if already_sampled {
            return;
        }
        self.prune_notes();
        match self.notes.get_mut(&frame_seq) {
            Some(note) => {
                note.loss_sampled = true;
                note.shard_cnt = shard_cnt;
            }
            None => {
                // 走到这里说明 note 已被裁剪掉，parity 不可知；填 0 让
                // 解码回退旧档位。正常路径下 note 在首个数据报就已建立。
                let mut note = FrameNote::new(shard_cnt, 0, None, None);
                note.loss_sampled = true;
                self.notes.insert(frame_seq, note);
            }
        }
        let lost = u32::try_from(missing).unwrap_or(u32::MAX);
        let total = u32::from(shard_cnt).max(1);
        self.adaptor.observe(lost, total);
    }

    /// 记住已交付帧，并按容量淘汰最旧记录。
    fn mark_completed(&mut self, frame_seq: u32) {
        self.completed.insert(frame_seq);
        while self.completed.len() > SCREEN_CHANNEL_COMPLETED_MEMORY {
            if self.completed.pop_first().is_none() {
                break;
            }
        }
    }

    /// 备注表超过容量时淘汰最旧条目。
    fn prune_notes(&mut self) {
        while self.notes.len() > SCREEN_CHANNEL_MAX_FRAME_NOTES {
            let Some(oldest) = self.notes.keys().next().copied() else {
                break;
            };
            self.notes.remove(&oldest);
        }
    }

    /// 生成一个 NACK 数据报。
    fn build_nack(&self, request: &NackRequest) -> Result<Vec<u8>, ChannelError> {
        let count = request.missing.len().min(SCREEN_NACK_LARGE_FRAME_MAX_MISSING);
        let count_u8 = u8::try_from(count)
            .map_err(|_| ChannelError::MalformedNack { reason: "nack entry count overflow" })?;
        let mut payload =
            Vec::with_capacity(SCREEN_NACK_PAYLOAD_HEADER_LEN + count * SCREEN_NACK_ENTRY_LEN);
        payload.push(request.round);
        payload.push(count_u8);
        for frag_idx in request.missing.iter().take(count) {
            payload.extend_from_slice(&frag_idx.to_be_bytes());
        }
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::Nack,
            0,
            self.agent_id,
            request.frame_seq,
            0,
            1,
        );
        self.key.seal(&header, &payload).map_err(ChannelError::Crypto)
    }

    /// 生成一个保活数据报。
    fn build_keepalive(&self) -> Result<Vec<u8>, ChannelError> {
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::KeepAlive,
            0,
            self.agent_id,
            self.next_send_seq,
            0,
            1,
        );
        self.key.seal(&header, &[]).map_err(ChannelError::Crypto)
    }

    /// 立刻补发一个保活包（建链时用，不等 10 s 定时器）。
    ///
    /// 发端刚打开 UDP 时，对端还没有任何「本端在线」的证据：首帧采集往往要
    /// 几十到几百毫秒，期间对端可能已经把这条链路判成静默。建链成功后立刻
    /// 补一个保活包，把「对端第一次看到本端」的延迟从首帧压到 0。
    ///
    /// 语义与 `poll` 里的定时保活完全一致：**不推进** `next_send_seq`，也
    /// 不计入 `stats.datagrams_sent`——保活不是画面数据，两个统计口径不能
    /// 因为入口不同就分叉。
    ///
    /// 发件箱已满时返回 `OutboxFull`：调用方只记日志，不要重试；下一拍
    /// `poll` 会照常补心跳。
    pub fn send_keepalive_now(&mut self, now_us: u64) -> Result<(), ChannelError> {
        if self.outbox.len() >= SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS {
            return Err(ChannelError::OutboxFull { queued: self.outbox.len(), incoming: 1 });
        }
        let datagram = self.build_keepalive()?;
        self.outbox.push_back(datagram);
        // 刷心跳起点：否则紧接着的一次 poll 会立刻再补一个，白占一次带宽。
        self.keepalive.on_send(now_us);
        Ok(())
    }

    /// 本会话连续成功发出的 IDR 请求次数（`reset` 清零）。
    ///
    /// 上层据此做降级：2 次降码率、3 次降分辨率（文档 §4.4）。
    pub fn idr_request_count(&self) -> u32 {
        self.idr_request_count
    }

    /// 下一次允许发送 IDR 请求的最早时刻，单位微秒（单调时钟）。
    ///
    /// 当前不在退避窗口内时返回 0，调用方可以立刻发。
    pub fn next_idr_allowed_us(&self) -> u64 {
        self.next_idr_allowed_us
    }

    /// 向对端请求一个关键帧（IDR）。
    ///
    /// 返回 `true` 表示请求已经进入发件箱；返回 `false` 表示被下列规则挡下，
    /// 调用方直接跳过即可，不要重试：
    ///
    /// 1. 连续请求已达 [`SCREEN_IDR_REQUEST_MAX_ATTEMPTS`] 次——应交给上层
    ///    降码率 / 降分辨率，而不是继续追问；
    /// 2. 与上一次请求的帧序号相同——同一帧不重复请求；
    /// 3. 仍在 [`SCREEN_IDR_REQUEST_BACKOFF_US`] 退避窗口内——200 ms 是
    ///    1 个 RTT，更快地追问只会在链路上堆一串过期请求。
    ///
    /// 判定顺序固定为「上限 → 去重 → 退避」：同一帧即使退避已到期，也仍
    /// 返回 `false`，符合文档「同一个已请求过的帧序号不重复请求」的约定。
    pub fn send_idr_request(&mut self, now_us: u64) -> Result<bool, ChannelError> {
        // 1) 次数上限：再发也不会有结果，交给上层降级。
        if self.idr_request_count >= SCREEN_IDR_REQUEST_MAX_ATTEMPTS {
            return Ok(false);
        }

        // 请求的永远是「下一帧」：序号只由发送帧推进，这里只读取。
        let target_seq = self.next_send_seq;

        // 2) 同一帧只请求一次：对端已经在编 IDR 的路上，重复请求只会让它
        //    在编码队列里插队，反而拖慢参考链恢复。
        if self.last_idr_seq == Some(target_seq) {
            return Ok(false);
        }

        // 3) 退避未到：窗口内的请求到达时目标帧多半已经过期。
        if now_us < self.next_idr_allowed_us {
            return Ok(false);
        }

        let datagram = self.build_idr_request()?;
        self.outbox.push_back(datagram);
        self.stats.idr_requests_sent += 1;
        self.idr_request_count += 1;
        self.last_idr_seq = Some(target_seq);
        self.next_idr_allowed_us = now_us.saturating_add(SCREEN_IDR_REQUEST_BACKOFF_US);
        // 请求本身也是「本端出声」，刷新保活起点，避免紧接着再补一个心跳。
        self.keepalive.on_send(now_us);
        Ok(true)
    }

    /// 生成一个 IDR 请求数据报。
    ///
    /// 线上格式（协议契约见文档 §4.4）：
    ///
    /// ```text
    /// 头:   datagram_type = IdrRequest, flags = 0,
    ///       frame_seq = 目标帧（下一帧的序号）, frag_idx = 0, frag_cnt = 1
    /// 载荷: [last_idr_seq u32 大端]
    ///       —— 上一次请求过的帧序号；从未请求过时写
    ///       SCREEN_IDR_REQUEST_NO_LAST_SEQ
    /// ```
    ///
    /// 载荷不是协议必需（对端当前只读头），但带上上次序号后，对端日志能
    /// 直接看出「这是第几次追问、上次追到哪一帧」，排障成本低得多。
    fn build_idr_request(&self) -> Result<Vec<u8>, ChannelError> {
        let last_seq = self.last_idr_seq.unwrap_or(SCREEN_IDR_REQUEST_NO_LAST_SEQ);
        let mut payload = Vec::with_capacity(SCREEN_IDR_REQUEST_PAYLOAD_LEN);
        payload.extend_from_slice(&last_seq.to_be_bytes());
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::IdrRequest,
            0,
            self.agent_id,
            self.next_send_seq,
            0,
            1,
        );
        self.key.seal(&header, &payload).map_err(ChannelError::Crypto)
    }
}

/// 解析 NACK 载荷，返回 `(round, missing)`。
fn parse_nack(payload: &[u8]) -> Option<(u8, Vec<u16>)> {
    if payload.len() < SCREEN_NACK_PAYLOAD_HEADER_LEN {
        return None;
    }
    let round = payload[0];
    let count = usize::from(payload[1]);
    if count > SCREEN_NACK_LARGE_FRAME_MAX_MISSING {
        return None;
    }
    let expected = SCREEN_NACK_PAYLOAD_HEADER_LEN + count * SCREEN_NACK_ENTRY_LEN;
    if payload.len() != expected {
        return None;
    }
    let mut missing = Vec::with_capacity(count);
    // 逐条读取分片号（每条 2 字节大端），此处按索引取值，避免切片迭代器的额外分配。
    for index in 0..count {
        let base = SCREEN_NACK_PAYLOAD_HEADER_LEN + index * SCREEN_NACK_ENTRY_LEN;
        missing.push(u16::from_be_bytes([payload[base], payload[base + 1]]));
    }
    Some((round, missing))
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screen::keepalive::{SCREEN_KEEPALIVE_INTERVAL_US, SCREEN_KEEPALIVE_TIMEOUT_US};
    use crate::screen::reassembly::{
        SCREEN_FRAME_DECODE_DEADLINE_US, SCREEN_FRAME_DROP_TIMEOUT_US,
    };
    use crate::screen::udp_header::SCREEN_UDP_HEADER_LEN;

    /// 收发两侧共用：同一个 agent_id + 同一把 32 字节会话密钥。
    const AGENT_ID: u32 = 7;

    /// 会话起点，取非零值避免「初值 0 恰好通过」。
    const T0: u64 = 1_000_000;

    /// 32 字节会话密钥，测试不追求随机性。
    fn session_key() -> [u8; 32] {
        [0x11; 32]
    }

    /// 建一条默认通道。
    fn make_channel() -> ScreenChannel {
        ScreenChannel::new(AGENT_ID, &session_key(), T0).unwrap()
    }

    /// 造一段可区分内容的测试帧。
    fn frame_of(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| seed.wrapping_add(i as u8)).collect()
    }

    /// 只解明文包头，不解密载荷。
    fn peek_header(datagram: &[u8]) -> ScreenUdpHeader {
        ScreenUdpHeader::parse(datagram).unwrap().0
    }

    /// 从动作列表里挑出第一帧。
    fn first_frame(actions: &[ChannelAction]) -> Option<(u32, bool, Vec<u8>)> {
        actions.iter().find_map(|action| match action {
            ChannelAction::Frame { frame_seq, is_idr, bytes, .. } => {
                Some((*frame_seq, *is_idr, bytes.clone()))
            }
            _ => None,
        })
    }

    /// 手工拼一个 18 字节包头（不做加密）。
    ///
    /// 用于构造 `ScreenUdpHeader::new` + `write_to` 会拒绝的畸形头：
    /// `frag_cnt = 0`、`frag_idx >= frag_cnt` 这类组合只能绕过构造校验。
    fn raw_header(
        datagram_type: u8,
        agent_id: u32,
        frame_seq: u32,
        frag_idx: u16,
        frag_cnt: u16,
    ) -> Vec<u8> {
        let mut bytes = vec![0u8; SCREEN_UDP_HEADER_LEN];
        bytes[0] = datagram_type;
        bytes[4..8].copy_from_slice(&agent_id.to_be_bytes());
        bytes[8..12].copy_from_slice(&frame_seq.to_be_bytes());
        bytes[12..14].copy_from_slice(&frag_idx.to_be_bytes());
        bytes[14..16].copy_from_slice(&frag_cnt.to_be_bytes());
        bytes
    }

    #[test]
    fn shard_headers_mark_fragments_flags_and_sequences() {
        let mut channel = make_channel();

        // 2048 字节小 P 帧走紧凑分片 RS(2,2) → 4 片。
        let p_frame = frame_of(2048, 0x10);
        assert_eq!(channel.send_frame(&p_frame, false, T0).unwrap(), 0);
        let p_datagrams = channel.poll_outgoing();
        assert_eq!(p_datagrams.len(), 4);
        for (index, datagram) in p_datagrams.iter().enumerate() {
            let header = peek_header(datagram);
            assert_eq!(header.datagram_type, ScreenUdpDatagramType::Data);
            assert_eq!(header.frame_seq, 0);
            assert_eq!(header.frag_idx, index as u16);
            assert_eq!(header.frag_cnt, 4);
            assert!(!header.is_idr());
            assert!(!header.is_retransmit());
            assert_eq!(header.is_last_fragment(), index == p_datagrams.len() - 1);
        }

        // 2048 字节小 I 帧走紧凑分片 RS(2,2) → 4 片，每片都带 IDR 标志。
        let i_frame = frame_of(2048, 0x40);
        assert_eq!(channel.send_frame(&i_frame, true, T0).unwrap(), 1);
        let i_datagrams = channel.poll_outgoing();
        assert_eq!(i_datagrams.len(), 4);
        for (index, datagram) in i_datagrams.iter().enumerate() {
            let header = peek_header(datagram);
            assert_eq!(header.frame_seq, 1);
            assert_eq!(header.frag_idx, index as u16);
            assert_eq!(header.frag_cnt, 4);
            assert!(header.is_idr());
            assert!(!header.is_retransmit());
            assert_eq!(header.is_last_fragment(), index == i_datagrams.len() - 1);
        }
    }

    #[test]
    fn pop_outgoing_drains_datagrams_in_fifo_order() {
        let mut channel = make_channel();
        assert_eq!(channel.send_frame(&frame_of(2048, 0x10), false, T0).unwrap(), 0);
        assert_eq!(channel.outbox_len(), 4);

        let first = channel.pop_outgoing().expect("first datagram must be queued");
        assert_eq!(peek_header(&first).frag_idx, 0);
        let rest = channel.poll_outgoing();
        assert_eq!(rest.len(), 3);
        for (index, datagram) in rest.iter().enumerate() {
            assert_eq!(peek_header(datagram).frag_idx, index as u16 + 1);
        }
        assert!(channel.pop_outgoing().is_none());
        assert_eq!(channel.outbox_len(), 0);
    }

    #[test]
    fn lossless_datagrams_deliver_the_original_frame() {
        let mut sender = make_channel();
        let mut receiver = make_channel();
        let frame = frame_of(2048, 0x33);

        let seq = sender.send_frame(&frame, false, T0).unwrap();
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 4);

        let mut actions = Vec::new();
        for datagram in &datagrams {
            actions.extend(receiver.on_datagram(datagram, T0));
        }

        let (frame_seq, is_idr, bytes) = first_frame(&actions).expect("帧应交付");
        assert_eq!(frame_seq, seq);
        assert!(!is_idr);
        assert_eq!(bytes, frame);
        assert_eq!(receiver.stats().frames_delivered, 1);
        assert_eq!(receiver.stats().datagrams_received, 4);
        assert_eq!(receiver.stats().datagrams_rejected, 0);
    }

    #[test]
    fn fec_recovers_one_lost_data_shard_and_ignores_lost_parity() {
        let mut sender = make_channel();
        let mut receiver = make_channel();
        let frame = frame_of(2048, 0x55);
        sender.send_frame(&frame, false, T0).unwrap();
        let datagrams = sender.poll_outgoing();

        // 丢一个数据片（RS(2,2) 下标 0 < 2），靠校验片恢复。
        for (index, datagram) in datagrams.iter().enumerate() {
            if index == 0 {
                continue;
            }
            receiver.on_datagram(datagram, T0);
        }
        let actions = receiver.poll(T0 + SCREEN_FRAME_DECODE_DEADLINE_US);
        let (_, _, bytes) = first_frame(&actions).expect("FEC 应救回一帧");
        assert_eq!(bytes, frame);
        assert_eq!(receiver.stats().fec_recoveries, 1);

        // 第二帧丢一个校验片（RS(2,2) 下标 3 >= 2），数据片齐全，不算 FEC 救回。
        let second = frame_of(2048, 0x77);
        let t1 = T0 + 200_000;
        sender.send_frame(&second, false, t1).unwrap();
        let datagrams = sender.poll_outgoing();
        for (index, datagram) in datagrams.iter().enumerate() {
            if index == 3 {
                continue;
            }
            receiver.on_datagram(datagram, t1);
        }
        let actions = receiver.poll(t1 + SCREEN_FRAME_DECODE_DEADLINE_US);
        let (_, _, bytes) = first_frame(&actions).expect("缺校验片不影响解码");
        assert_eq!(bytes, second);
        assert_eq!(receiver.stats().fec_recoveries, 1);
        assert_eq!(receiver.stats().frames_delivered, 2);
    }

    #[test]
    fn nack_requests_missing_shards_and_retransmits_them() {
        let mut sender = make_channel();
        let mut receiver = make_channel();
        // 12,500 B 满额 P 帧对应 RS(11,2) 共 13 片，丢 3 个数据片验证 NACK 重传闭环。
        let frame = frame_of(12_500, 0x99);

        sender.send_frame(&frame, false, T0).unwrap();
        let originals = sender.poll_outgoing();
        assert_eq!(originals.len(), 13);

        // 丢 3 个数据片，超过 2 片校验的恢复能力。
        let lost = [0usize, 4, 9];
        for (index, datagram) in originals.iter().enumerate() {
            if lost.contains(&index) {
                continue;
            }
            receiver.on_datagram(datagram, T0);
        }

        // 30 ms 到期：FEC 解不出来，转入 NACK。
        let actions = receiver.poll(T0 + SCREEN_FRAME_DECODE_DEADLINE_US);
        assert!(first_frame(&actions).is_none());
        let nacks = receiver.poll_outgoing();
        assert_eq!(nacks.len(), 1);

        let key = ScreenKey::derive(&session_key(), AGENT_ID).unwrap();
        let (header, payload) = key.open(&nacks[0]).unwrap();
        assert_eq!(header.datagram_type, ScreenUdpDatagramType::Nack);
        assert_eq!(header.frame_seq, 0);
        let (round, missing) = parse_nack(&payload).expect("NACK 载荷应合法");
        assert_eq!(round, 1);
        assert_eq!(missing, vec![0, 4, 9]);

        // 发送端按 NACK 从环形缓冲取原包，解密后改重传标志位再重封。
        let now = T0 + SCREEN_FRAME_DECODE_DEADLINE_US;
        assert!(sender.on_datagram(&nacks[0], now).is_empty());
        let retransmits = sender.poll_outgoing();
        assert_eq!(retransmits.len(), 3);
        for (slot, datagram) in retransmits.iter().enumerate() {
            let index = lost[slot];
            let retransmit_header = peek_header(datagram);
            assert!(retransmit_header.is_retransmit());
            assert_eq!(datagram[1], originals[index][1] | SCREEN_UDP_FLAG_RETRANSMIT);
            let (original_header, original_payload) = key.open(&originals[index]).unwrap();
            let (_, retransmit_payload) = key.open(datagram).unwrap();
            assert_eq!(original_header.frame_seq, retransmit_header.frame_seq);
            assert_eq!(original_header.frag_idx, retransmit_header.frag_idx);
            assert_eq!(original_payload, retransmit_payload);
        }
        assert_eq!(sender.stats().retransmits_sent, 3);

        // 补片回灌接收端后整帧凑齐并交付。
        let mut delivered = None;
        for datagram in &retransmits {
            for action in receiver.on_datagram(datagram, now + 10_000) {
                if let ChannelAction::Frame { bytes, .. } = action {
                    delivered = Some(bytes);
                }
            }
        }
        assert_eq!(delivered.expect("补片后应交付"), frame);
    }

    #[test]
    fn foreign_agent_id_datagrams_are_rejected_without_events() {
        let mut other = ScreenChannel::new(2, &session_key(), T0).unwrap();
        let mut receiver = ScreenChannel::new(1, &session_key(), T0).unwrap();

        other.send_frame(&frame_of(2048, 0xAB), false, T0).unwrap();
        let datagrams = other.poll_outgoing();
        assert_eq!(datagrams.len(), 4);

        for datagram in &datagrams {
            assert!(receiver.on_datagram(datagram, T0).is_empty());
        }
        assert_eq!(receiver.stats().datagrams_rejected, 4);
        assert_eq!(receiver.stats().datagrams_received, 0);
    }

    #[test]
    fn keepalive_fires_every_ten_seconds_and_peer_death_is_reported_once() {
        let mut channel = make_channel();

        // 10 s 到点补发心跳（含等号边界）。
        let actions = channel.poll(T0 + SCREEN_KEEPALIVE_INTERVAL_US);
        assert!(actions.is_empty());
        let outgoing = channel.poll_outgoing();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(peek_header(&outgoing[0]).datagram_type, ScreenUdpDatagramType::KeepAlive);

        // 30 s 无入站包判死，且只报一次。
        let actions = channel.poll(T0 + SCREEN_KEEPALIVE_TIMEOUT_US);
        assert!(actions.iter().any(|action| matches!(action, ChannelAction::PeerDead)));
        let actions = channel.poll(T0 + SCREEN_KEEPALIVE_TIMEOUT_US + 1_000_000);
        assert!(!actions.iter().any(|action| matches!(action, ChannelAction::PeerDead)));

        // 本地发送会刷新心跳起点：5 s 后发帧，10 s 时不应再补心跳。
        let mut refreshed = make_channel();
        refreshed.send_frame(&frame_of(64, 0x01), false, T0 + 5_000_000).unwrap();
        refreshed.poll_outgoing();
        let actions = refreshed.poll(T0 + SCREEN_KEEPALIVE_INTERVAL_US);
        assert!(actions.is_empty());
        assert!(refreshed.poll_outgoing().is_empty());
    }
    #[test]
    fn send_keepalive_now_enqueues_keepalive_without_consuming_frame_seq() {
        let mut channel = make_channel();

        channel.send_keepalive_now(T0).unwrap();
        assert_eq!(channel.outbox_len(), 1);
        // 保活不是画面数据：发送统计保持不变。
        assert_eq!(channel.stats().datagrams_sent, 0);

        let outgoing = channel.poll_outgoing();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(peek_header(&outgoing[0]).datagram_type, ScreenUdpDatagramType::KeepAlive);
        assert_eq!(channel.outbox_len(), 0);

        // 心跳起点被刷新：不到下一个 10 s 周期不会再补一个。
        assert!(channel.poll(T0 + SCREEN_KEEPALIVE_INTERVAL_US - 1).is_empty());
        assert!(channel.poll_outgoing().is_empty());

        // 连调两次累计两个，不互相覆盖。
        channel.send_keepalive_now(T0 + SCREEN_KEEPALIVE_INTERVAL_US).unwrap();
        channel.send_keepalive_now(T0 + SCREEN_KEEPALIVE_INTERVAL_US).unwrap();
        assert_eq!(channel.poll_outgoing().len(), 2);

        // 保活不推进画面序号：紧接着的首帧仍是 0。
        let mut peer = ScreenChannel::new(AGENT_ID, &session_key(), T0).unwrap();
        channel.send_frame(&frame_of(32, 0x5A), false, T0 + SCREEN_KEEPALIVE_INTERVAL_US).unwrap();
        let mut delivered = None;
        for datagram in &channel.poll_outgoing() {
            for action in peer.on_datagram(datagram, T0 + SCREEN_KEEPALIVE_INTERVAL_US) {
                if let ChannelAction::Frame { frame_seq, .. } = action {
                    delivered = Some(frame_seq);
                }
            }
        }
        assert_eq!(delivered, Some(0));
    }

    #[test]
    fn malformed_datagrams_bump_rejection_counter_without_protocol_events() {
        let mut channel = make_channel();

        // type=4 未定义。
        let unknown_type = raw_header(4, AGENT_ID, 0, 0, 1);
        // 长度 17，连头都不够。
        let too_short = vec![0u8; SCREEN_UDP_HEADER_LEN - 1];
        // frag_cnt = 0。
        let zero_fragments = raw_header(0, AGENT_ID, 0, 0, 0);
        // frag_idx = 5 但 frag_cnt = 5，越界。
        let index_out_of_range = raw_header(0, AGENT_ID, 0, 5, 5);

        for datagram in [&unknown_type, &too_short, &zero_fragments, &index_out_of_range] {
            let actions = channel.on_datagram(datagram, T0);
            assert!(actions.is_empty());
        }
        assert_eq!(channel.stats().datagrams_rejected, 4);
        assert_eq!(channel.stats().datagrams_received, 0);
    }

    #[test]
    fn idr_request_reaches_peer_and_updates_both_sides() {
        let mut watcher = make_channel();
        let mut agent = make_channel();

        assert!(watcher.send_idr_request(T0).unwrap());
        assert_eq!(watcher.stats().idr_requests_sent, 1);
        assert_eq!(watcher.idr_request_count(), 1);
        assert_eq!(watcher.next_idr_allowed_us(), T0 + SCREEN_IDR_REQUEST_BACKOFF_US);

        let datagrams = watcher.poll_outgoing();
        assert_eq!(datagrams.len(), 1);
        let header = peek_header(&datagrams[0]);
        assert_eq!(header.datagram_type, ScreenUdpDatagramType::IdrRequest);
        assert_eq!(header.flags, 0);
        assert_eq!(header.frag_idx, 0);
        assert_eq!(header.frag_cnt, 1);

        // 首次请求的载荷应写「从未请求过」的哨兵值。
        let key = ScreenKey::derive(&session_key(), AGENT_ID).unwrap();
        let (_, payload) = key.open(&datagrams[0]).unwrap();
        assert_eq!(payload.len(), SCREEN_IDR_REQUEST_PAYLOAD_LEN);
        let mut raw = [0u8; SCREEN_IDR_REQUEST_PAYLOAD_LEN];
        raw.copy_from_slice(&payload);
        assert_eq!(u32::from_be_bytes(raw), SCREEN_IDR_REQUEST_NO_LAST_SEQ);

        let actions = agent.on_datagram(&datagrams[0], T0);
        assert!(
            actions.iter().any(|action| matches!(action, ChannelAction::IdrRequested { .. })),
            "对端应产出 IdrRequested 事件"
        );
        assert_eq!(agent.stats().idr_requests_received, 1);
        assert_eq!(agent.stats().idr_requests_sent, 0);
    }

    #[test]
    fn duplicate_idr_request_for_same_frame_is_suppressed() {
        let mut channel = make_channel();
        assert!(channel.send_idr_request(T0).unwrap());
        channel.poll_outgoing();

        // 退避已到期（正好是 200 ms 边界），但帧序号没变：去重规则必须
        // 先于「允许发送」生效，否则同一帧会被反复追问。
        let later = T0 + SCREEN_IDR_REQUEST_BACKOFF_US;
        assert!(!channel.send_idr_request(later).unwrap());
        assert_eq!(channel.stats().idr_requests_sent, 1);
        assert_eq!(channel.idr_request_count(), 1);
        assert!(channel.poll_outgoing().is_empty());
    }

    #[test]
    fn idr_request_is_backed_off_for_one_rtt() {
        let mut channel = make_channel();
        assert!(channel.send_idr_request(T0).unwrap());
        channel.poll_outgoing();

        // 推进一帧让目标序号变化，排除去重规则的干扰。
        channel.send_frame(&frame_of(64, 0x21), false, T0).unwrap();
        channel.poll_outgoing();

        // 199.999 ms：仍在退避窗口内。
        assert!(!channel.send_idr_request(T0 + SCREEN_IDR_REQUEST_BACKOFF_US - 1).unwrap());
        // 正好 200 ms：边界放行。
        assert!(channel.send_idr_request(T0 + SCREEN_IDR_REQUEST_BACKOFF_US).unwrap());
        assert_eq!(channel.stats().idr_requests_sent, 2);
    }

    #[test]
    fn idr_requests_stop_at_three_attempts() {
        let mut channel = make_channel();
        for round in 0..SCREEN_IDR_REQUEST_MAX_ATTEMPTS {
            // 每轮先发一帧换一个目标序号，绕过去重规则。
            channel.send_frame(&frame_of(64, round as u8), false, T0).unwrap();
            channel.poll_outgoing();
            let now = T0 + u64::from(round) * SCREEN_IDR_REQUEST_BACKOFF_US;
            assert!(channel.send_idr_request(now).unwrap(), "第 {round} 次应放行");
            channel.poll_outgoing();
        }
        assert_eq!(channel.stats().idr_requests_sent, 3);
        assert_eq!(channel.idr_request_count(), SCREEN_IDR_REQUEST_MAX_ATTEMPTS);

        // 第 4 次：即使换了帧、退避也早已到期，仍应被上限拦下。
        channel.send_frame(&frame_of(64, 0x99), false, T0).unwrap();
        channel.poll_outgoing();
        let now = T0 + SCREEN_IDR_REQUEST_BACKOFF_US * u64::from(SCREEN_IDR_REQUEST_MAX_ATTEMPTS);
        assert!(!channel.send_idr_request(now).unwrap());
        assert_eq!(channel.stats().idr_requests_sent, 3);
    }

    #[test]
    fn idr_request_payload_records_previous_requested_frame() {
        let mut channel = make_channel();
        assert!(channel.send_idr_request(T0).unwrap());
        channel.poll_outgoing();

        // 发一帧让去重放行；第二次请求的载荷应带上第一次请求的帧序号。
        channel.send_frame(&frame_of(64, 0x31), false, T0).unwrap();
        channel.poll_outgoing();
        assert!(channel.send_idr_request(T0 + SCREEN_IDR_REQUEST_BACKOFF_US).unwrap());
        let datagrams = channel.poll_outgoing();
        assert_eq!(datagrams.len(), 1);

        let key = ScreenKey::derive(&session_key(), AGENT_ID).unwrap();
        let (header, payload) = key.open(&datagrams[0]).unwrap();
        let mut raw = [0u8; SCREEN_IDR_REQUEST_PAYLOAD_LEN];
        raw.copy_from_slice(&payload);
        // 第一次请求时还没发过帧，目标序号是 0，因此这里应回报 0。
        assert_eq!(u32::from_be_bytes(raw), 0);
        // 包头 frame_seq 是当前下一帧序号（已发过 1 帧，所以是 1）。
        assert_eq!(header.frame_seq, 1);
    }

    #[test]
    fn late_parity_shard_after_deadline_recovers_frame_via_fec_retry() {
        let mut sender = ScreenChannel::new(AGENT_ID, &session_key(), T0).unwrap();
        sender.send_frame(&frame_of(2048, 0x33), false, T0).unwrap();
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 4, "2048 B P 帧应为 2 数据片 + 2 校验片");

        let mut receiver = make_channel();
        // 只到第 0 片：数据片 1 与两片校验片都缺，30 ms 首轮 FEC 必然失败。
        receiver.on_datagram(&datagrams[0], T0);
        let deadline_actions = receiver.poll(T0 + SCREEN_FRAME_DECODE_DEADLINE_US);
        assert!(first_frame(&deadline_actions).is_none());

        // 40 ms 迟到的第 0 片校验片到达：缺 1 个数据片、正好有 1 片校验，
        // 应在补齐这一步就重试 FEC 成功，而不是等到 200 ms 报丢帧。
        let late = receiver.on_datagram(&datagrams[2], T0 + 40_000);
        let Some((frame_seq, is_idr, bytes)) = first_frame(&late) else {
            panic!("补到足够校验片后应通过 FEC 重试恢复整帧");
        };
        assert_eq!(frame_seq, 0);
        assert!(!is_idr);
        assert_eq!(bytes, frame_of(2048, 0x33));

        // 重组表里的占位仍会到 200 ms 到期，但已交付帧不得再报 FrameDropped。
        let tail_actions = receiver.poll(T0 + SCREEN_FRAME_DROP_TIMEOUT_US);
        assert!(
            !tail_actions.iter().any(|action| matches!(action, ChannelAction::FrameDropped { .. })),
            "已靠 FEC 重试交付的帧不能再计丢帧"
        );
    }

    #[test]
    fn reset_idr_request_state_keeps_reassembly_and_allows_repeat() {
        let mut sender = ScreenChannel::new(AGENT_ID, &session_key(), T0).unwrap();
        sender.send_frame(&frame_of(2048, 0x21), false, T0).unwrap();
        let datagrams = sender.poll_outgoing();
        let mut receiver = make_channel();
        receiver.on_datagram(&datagrams[0], T0);
        assert_eq!(receiver.pending_frames(), 1, "只喂首片应留下在途帧");

        assert!(receiver.send_idr_request(T0).unwrap());
        let first = receiver.poll_outgoing();
        assert_eq!(first.len(), 1);
        assert_eq!(peek_header(&first[0]).datagram_type, ScreenUdpDatagramType::IdrRequest);

        // 只清 IDR 门控后，同一目标序号应能再次请求，且在途重组帧仍在。
        receiver.reset_idr_request_state();
        assert_eq!(receiver.pending_frames(), 1, "清 IDR 门控不得丢在途帧");
        assert!(receiver.send_idr_request(T0).unwrap());
        let second = receiver.poll_outgoing();
        assert_eq!(second.len(), 1);
        assert_eq!(peek_header(&second[0]).datagram_type, ScreenUdpDatagramType::IdrRequest);
    }

    #[test]
    fn reset_clears_idr_request_state() {
        let mut channel = make_channel();
        assert!(channel.send_idr_request(T0).unwrap());
        channel.send_frame(&frame_of(64, 0x41), false, T0).unwrap();
        assert!(channel.send_idr_request(T0 + SCREEN_IDR_REQUEST_BACKOFF_US).unwrap());
        assert_eq!(channel.idr_request_count(), 2);

        channel.reset(T0 + 1_000_000);
        assert_eq!(channel.idr_request_count(), 0);
        assert_eq!(channel.next_idr_allowed_us(), 0);
        // 次数、去重、退避全部清零，reset 后立刻请求应放行。
        assert!(channel.send_idr_request(T0 + 1_000_001).unwrap());
    }

    #[test]
    fn reset_clears_next_send_seq_and_outbox() {
        let mut channel = make_channel();
        channel.send_frame(&frame_of(64, 0x01), false, T0).unwrap();
        channel.send_frame(&frame_of(64, 0x02), false, T0).unwrap();
        assert_eq!(channel.next_send_seq(), 2);
        channel.send_frame(&frame_of(64, 0x03), false, T0).unwrap();
        channel.poll_outgoing();
        assert_eq!(channel.next_send_seq(), 3);

        channel.reset(T0 + 1_000_000);
        // reset 后 seq 必须回到 0，发送队列与重组表清空。
        assert_eq!(channel.next_send_seq(), 0);
        assert!(channel.poll_outgoing().is_empty());
        assert_eq!(channel.pending_frames(), 0);
        assert_eq!(channel.send_frame(&frame_of(64, 0x04), false, T0 + 1_000_001).unwrap(), 0);
    }

    #[test]
    fn send_frame_allows_max_sequence_then_rejects_with_sequence_exhausted() {
        let mut channel = make_channel();
        // 直接把序号推到 u32::MAX：这是 u32 空间里最后一帧。
        // 测试模块是 channel 的子模块，可以直接访问私有字段，无需扩大可见性。
        channel.next_send_seq = u32::MAX;
        assert_eq!(channel.send_frame(&frame_of(64, 0x51), false, T0).unwrap(), u32::MAX);
        // 先清空发件箱，便于证明被拒绝的调用不会半截入队。
        assert!(!channel.poll_outgoing().is_empty());

        // u32::MAX 本身已成功发出；再发就必然回绕复用 nonce，必须拒绝。
        let err = channel.send_frame(&frame_of(64, 0x52), false, T0).unwrap_err();
        assert!(matches!(err, ChannelError::SequenceExhausted));
        // 被拒绝的调用不推进序号、不向发件箱追加数据报。
        assert_eq!(channel.next_send_seq(), u32::MAX);
        assert!(channel.poll_outgoing().is_empty());
    }

    #[test]
    fn reset_clears_sequence_exhaustion_and_allows_restart_from_zero() {
        let mut channel = make_channel();
        channel.next_send_seq = u32::MAX;
        channel.send_frame(&frame_of(64, 0x61), false, T0).unwrap();
        assert!(matches!(
            channel.send_frame(&frame_of(64, 0x62), false, T0),
            Err(ChannelError::SequenceExhausted)
        ));

        channel.reset(T0 + 1_000_000);
        // reset 前由调用方换好新密钥，序号从 0 重新开始。
        assert_eq!(channel.next_send_seq(), 0);
        assert_eq!(channel.send_frame(&frame_of(64, 0x63), false, T0 + 1_000_001).unwrap(), 0);
    }

    #[test]
    fn send_frame_rejects_when_outbox_would_overflow() {
        use crate::screen::fec::FecProfile;
        let mut channel = make_channel();
        // 12,500 B P 帧走 RS(11,2)=13 片：39 × 13 = 507，再塞 13 片超过 512 上限。
        let p_frame = frame_of(12_500, 0x10);
        let p_shards = FecProfile::fit(false, false, p_frame.len()).total_shards();
        let full_frames = SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS / p_shards;
        for _ in 0..full_frames {
            channel.send_frame(&p_frame, false, T0).unwrap();
        }
        let queued = full_frames * p_shards;
        assert_eq!(channel.next_send_seq(), full_frames as u32);

        let err = channel.send_frame(&p_frame, false, T0).unwrap_err();
        assert!(matches!(
            err,
            ChannelError::OutboxFull { queued: q, incoming }
                if q == full_frames * p_shards && incoming == p_shards
        ));
        // 被拒绝的帧不能推进序号，也不能半截入队。
        assert_eq!(channel.next_send_seq(), full_frames as u32);
        assert_eq!(channel.poll_outgoing().len(), queued);
    }

    #[test]
    fn single_byte_frame_uses_compact_profile_shard_count() {
        use crate::screen::fec::FecProfile;
        // 1 字节小帧按紧凑 FEC 切为 RS(1,2)（3 包），避免白发 13 / 125 个空数据报。
        let mut channel = make_channel();
        assert_eq!(channel.send_frame(&[0xA5], false, T0).unwrap(), 0);
        assert_eq!(channel.poll_outgoing().len(), FecProfile::fit(false, false, 1).total_shards());
        assert_eq!(channel.send_frame(&[0x5A], true, T0).unwrap(), 1);
        assert_eq!(channel.poll_outgoing().len(), FecProfile::fit(true, false, 1).total_shards());
    }

    #[test]
    fn peer_dead_threshold_is_exact() {
        let mut channel = make_channel();
        // 判死阈值前 1 微秒仍视为存活。
        let actions = channel.poll(T0 + SCREEN_KEEPALIVE_TIMEOUT_US - 1);
        assert!(!actions.iter().any(|action| matches!(action, ChannelAction::PeerDead)));
        // 恰好到阈值立即判死。
        let actions = channel.poll(T0 + SCREEN_KEEPALIVE_TIMEOUT_US);
        assert!(actions.iter().any(|action| matches!(action, ChannelAction::PeerDead)));
    }
    #[test]
    fn large_idr_is_encoded_and_delivered_end_to_end() {
        // 复现真机 Specter 1080p 关键帧：168,488 B。旧实现按 RS(104,21)
        // 切成 1621 B/片，超过 1200 B 上限，整帧被拒。动态扩片后应为
        // k=141、m=29、总片数 170，单片 1195 B。
        let frame = frame_of(168_488, 0x5A);
        let mut sender = make_channel();
        let mut receiver = make_channel();

        let seq = sender.send_frame(&frame, true, T0).expect("大 IDR 必须能编码");
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 170);
        for datagram in &datagrams {
            let header = peek_header(datagram);
            assert!(header.is_idr());
            assert_eq!(header.frag_cnt, 170);
            assert_eq!(header.parity(), 29, "flags bit3..7 必须携带真实 m");
        }

        let mut actions = Vec::new();
        for datagram in &datagrams {
            actions.extend(receiver.on_datagram(datagram, T0));
        }
        let (frame_seq, is_idr, bytes) = first_frame(&actions).expect("大 IDR 应完整交付");
        assert_eq!(frame_seq, seq);
        assert!(is_idr);
        assert_eq!(bytes, frame);
        assert_eq!(receiver.stats().frames_delivered, 1);
    }

    #[test]
    fn zero_parity_falls_back_to_legacy_profile() {
        // 旧发送端不写 flags bit3..7。接收端必须把 parity=0 当成旧版本，
        // 用 frag_cnt 反查 RS(11,2)，否则 13 片旧帧会被误判。
        let frame = frame_of(12_500, 0x6C);
        let mut sender = make_channel();
        let mut receiver = make_channel();
        let seq = sender.send_frame(&frame, false, T0).unwrap();
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 13);
        let key = ScreenKey::derive(&session_key(), AGENT_ID).unwrap();
        let datagrams: Vec<Vec<u8>> = datagrams
            .iter()
            .map(|datagram| {
                let (mut header, payload) = key.open(datagram).unwrap();
                // 只清高 5 位，低三位的 IDR / 末片 / 重传标志原样保留。
                header.flags &= 0b0000_0111;
                assert_eq!(header.parity(), 0);
                key.seal(&header, &payload).unwrap()
            })
            .collect();

        let mut actions = Vec::new();
        for datagram in &datagrams {
            actions.extend(receiver.on_datagram(datagram, T0));
        }
        let (frame_seq, _, bytes) = first_frame(&actions).expect("旧档位应正常解码");
        assert_eq!(frame_seq, seq);
        assert_eq!(bytes, frame);
        assert_eq!(receiver.stats().frames_delivered, 1);
    }

    #[test]
    fn multi_block_large_idr_delivers_original_frame() {
        // 超过单块最大 268,796 B 的帧：前 2 块固定 255 片，尾块 12,345 B
        // 用变长档位 k=11,m=2 共 13 片（不再补满 255 包）。
        let frame = frame_of(FEC_MULTI_BLOCK_MAX_RAW_BYTES * 2 + 12_345, 0x7A);
        let tail_profile = crate::screen::fec::multi_block_profile_for_chunk(12_345);
        assert_eq!((tail_profile.data_shards, tail_profile.parity_shards), (11, 2));
        let expected_datagrams = 2 * FEC_MULTI_BLOCK_TOTAL_SHARDS + tail_profile.total_shards();
        let mut sender = make_channel();
        let mut receiver = make_channel();

        let seq = sender.send_frame(&frame, true, T0).expect("大 IDR 应能按多块编码");
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), expected_datagrams);
        for (index, datagram) in datagrams.iter().enumerate() {
            let header = peek_header(datagram);
            assert_eq!(header.frame_seq, seq);
            assert_eq!(header.frag_idx as usize, index);
            assert_eq!(header.frag_cnt as usize, datagrams.len());
            assert!(header.is_idr());
            let expected_parity = if index < 2 * FEC_MULTI_BLOCK_TOTAL_SHARDS {
                crate::screen::fec::FEC_MULTI_BLOCK_PARITY_SHARDS
            } else {
                tail_profile.parity_shards
            };
            assert_eq!(header.parity() as usize, expected_parity);
            assert_eq!(
                header.multi_block_tail_profile(),
                Some((tail_profile.data_shards as u8, tail_profile.parity_shards as u8))
            );
            assert_eq!(header.is_last_fragment(), index + 1 == datagrams.len());
        }

        let mut actions = Vec::new();
        for datagram in &datagrams {
            actions.extend(receiver.on_datagram(datagram, T0));
        }
        let (frame_seq, is_idr, bytes) = first_frame(&actions).expect("多块大帧应完整交付");
        assert_eq!(frame_seq, seq);
        assert!(is_idr);
        assert_eq!(bytes, frame);
        assert_eq!(sender.next_send_seq(), 1);
        assert_eq!(receiver.stats().frames_delivered, 1);
        assert_eq!(receiver.stats().datagrams_received, datagrams.len() as u64);
        assert_eq!(receiver.stats().datagrams_rejected, 0);
    }

    #[test]
    fn multi_block_fec_recovers_missing_data_shards_per_block() {
        let frame = frame_of(FEC_MULTI_BLOCK_MAX_RAW_BYTES * 2 + 5_000, 0x5B);
        let tail_profile = crate::screen::fec::multi_block_profile_for_chunk(5_000);
        assert_eq!((tail_profile.data_shards, tail_profile.parity_shards), (5, 2));
        let expected_datagrams = 2 * FEC_MULTI_BLOCK_TOTAL_SHARDS + tail_profile.total_shards();
        let mut sender = make_channel();
        let mut receiver = make_channel();
        sender.send_frame(&frame, true, T0).expect("多块 IDR 应能编码");
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), expected_datagrams);

        // 每个块各丢一个数据片，块内 FEC 必须各自补齐后再拼接。
        let dropped =
            [0usize, FEC_MULTI_BLOCK_TOTAL_SHARDS + 7, 2 * FEC_MULTI_BLOCK_TOTAL_SHARDS + 1];
        for (index, datagram) in datagrams.iter().enumerate() {
            if dropped.contains(&index) {
                continue;
            }
            receiver.on_datagram(datagram, T0);
        }
        let deadline_us =
            crate::screen::reassembly::frame_decode_deadline_us(datagrams.len() as u16);
        let actions = receiver.poll(T0 + deadline_us);
        let (_, _, bytes) = first_frame(&actions).expect("多块 FEC 应联手救回整帧");
        assert_eq!(bytes, frame);
        assert_eq!(receiver.stats().fec_recoveries, 1);
    }

    #[test]
    fn native_3440x1440_sized_idr_fits_multi_block_limits() {
        // 本机 3440×1440 硬件 IDR 实测约 1.04 MB：3 个满块 765 片 +
        // 尾块 232,446 B（k=194,m=27，221 片）= 986 片。
        let frame = frame_of(1_038_834, 0x33);
        let mut sender = make_channel();
        let mut receiver = make_channel();

        sender.send_frame(&frame, true, T0).expect("1MB 级硬件 IDR 必须能编码");
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 3 * FEC_MULTI_BLOCK_TOTAL_SHARDS + 221);
        assert_eq!(datagrams.len(), 986);
        assert_eq!(
            peek_header(&datagrams[datagrams.len() - 1]).multi_block_tail_profile(),
            Some((194, 27))
        );
        assert!(datagrams.len() <= SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS);
        assert!(datagrams.len() <= crate::screen::reassembly::SCREEN_REASSEMBLY_MAX_SHARDS);

        let mut actions = Vec::new();
        for datagram in &datagrams {
            actions.extend(receiver.on_datagram(datagram, T0));
        }
        let (_, is_idr, bytes) = first_frame(&actions).expect("1MB 级 IDR 应完整交付");
        assert!(is_idr);
        assert_eq!(bytes, frame);
    }

    #[test]
    fn frame_exceeding_multi_block_limit_is_rejected_cleanly() {
        let len = FEC_MULTI_BLOCK_MAX_RAW_BYTES * FEC_MULTI_BLOCK_MAX_BLOCKS + 1;
        let frame = vec![0u8; len];
        let mut sender = make_channel();
        let err = sender.send_frame(&frame, true, T0).unwrap_err();
        assert!(matches!(
            err,
            ChannelError::Fec(FecError::FrameTooManyBlocks {
                blocks,
                max_blocks,
                ..
            }) if blocks == FEC_MULTI_BLOCK_MAX_BLOCKS + 1 && max_blocks == FEC_MULTI_BLOCK_MAX_BLOCKS
        ));
        assert_eq!(sender.next_send_seq(), 0);
        assert!(sender.poll_outgoing().is_empty());
    }

    #[test]
    fn legacy_fixed_multi_block_without_tail_descriptor_still_decodes() {
        // 模拟旧发送端：总片数恰为 3×255，且 reserved2 全 0。
        let frame = frame_of(FEC_MULTI_BLOCK_MAX_RAW_BYTES * 3, 0x44);
        let mut sender = make_channel();
        let mut receiver = make_channel();
        sender.send_frame(&frame, true, T0).expect("旧格式等价大帧应能编码");
        let datagrams = sender.poll_outgoing();
        assert_eq!(datagrams.len(), 3 * FEC_MULTI_BLOCK_TOTAL_SHARDS);
        let key = ScreenKey::derive(&session_key(), AGENT_ID).unwrap();
        let datagrams: Vec<Vec<u8>> = datagrams
            .iter()
            .map(|datagram| {
                let (mut header, payload) = key.open(datagram).unwrap();
                header.reserved2 = 0;
                assert_eq!(header.multi_block_tail_profile(), None);
                key.seal(&header, &payload).unwrap()
            })
            .collect();
        let mut actions = Vec::new();
        for datagram in &datagrams {
            actions.extend(receiver.on_datagram(datagram, T0));
        }
        let (_, _, bytes) = first_frame(&actions).expect("旧固定 255 片/块应继续可解");
        assert_eq!(bytes, frame);
        assert_eq!(receiver.stats().frames_delivered, 1);
    }

    #[test]
    fn max_multi_block_capacity_covers_4k_and_matches_limits() {
        let max_raw = FEC_MULTI_BLOCK_MAX_RAW_BYTES * FEC_MULTI_BLOCK_MAX_BLOCKS;
        assert!(max_raw >= 4 * 1024 * 1024, "多块上限应覆盖 4K 高复杂度 IDR");
        let max_shards = FEC_MULTI_BLOCK_MAX_BLOCKS * FEC_MULTI_BLOCK_TOTAL_SHARDS;
        assert_eq!(max_shards, crate::screen::reassembly::SCREEN_REASSEMBLY_MAX_SHARDS);
        assert!(max_shards <= SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS);
        let max_wire_bytes = max_shards * crate::screen::udp_header::SCREEN_UDP_MAX_DATAGRAM_LEN;
        assert!(
            max_wire_bytes <= crate::screen::ring_buffer::SCREEN_RING_MAX_BYTES,
            "最大多块帧必须完整留在重传环内"
        );
    }

    #[test]
    fn multi_block_tail_profile_keeps_wire_limit_and_small_tail_packet_count() {
        let tiny = crate::screen::fec::multi_block_profile_for_chunk(1);
        assert_eq!((tiny.data_shards, tiny.parity_shards), (1, 2));
        let full = crate::screen::fec::multi_block_profile_for_chunk(FEC_MULTI_BLOCK_MAX_RAW_BYTES);
        assert_eq!(
            (full.data_shards, full.parity_shards),
            (
                crate::screen::fec::FEC_MULTI_BLOCK_DATA_SHARDS,
                crate::screen::fec::FEC_MULTI_BLOCK_PARITY_SHARDS
            )
        );
        let encoded = crate::screen::fec::encode(full, &vec![0u8; FEC_MULTI_BLOCK_MAX_RAW_BYTES])
            .expect("完整尾块必须可编码");
        assert!(encoded.shard_size <= crate::screen::udp_header::SCREEN_UDP_MAX_PAYLOAD);
    }
}
