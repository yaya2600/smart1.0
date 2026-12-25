//! SmartLink UDP 数据报头（18 字节）编解码。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §4.1 / §4.2 / §7.1（U1）。
//!
//! 布局（大端，总长固定 18 字节，后面直接跟载荷）：
//!
//! ```text
//! 0  type       u8     0=data 1=nack 2=idr_req 3=keepalive
//! 1  flags      u8     bit0=IDR bit1=last_frag bit2=retransmit bit3..7=parity
//! 2  reserved   u16    发送端写 0，接收端忽略
//! 4  agent_id   u32    明文，供接收端查密钥表
//! 8  frame_seq  u32    明文
//! 12 frag_idx   u16
//! 14 frag_cnt   u16
//! 16 ext        u16    多块尾块描述（0=旧固定 255 片/块；低 8 位尾块 k，
//!                      bit8..12 尾块 m；高位保留写 0）
//! 18 payload    载荷，≤1200 字节
//! ```
//!
//! **前 16 字节必须明文**：接收端拿到一个数据报时还不知道它属于哪个
//! agent，必须先读 `agent_id` 才能从密钥表里取到会话密钥，才能解密
//! 载荷。这是协议设计约束，不是漏加密。真正需要保密的是 H.264 载荷。
//!
//! 本模块只做「字节 ↔ 结构体」的纯函数转换与范围校验，不碰 socket、
//! 不碰时钟，便于在两个 agent 与 teamserver 之间共用同一套单测。

use std::fmt;
use std::ops::Range;

use super::reassembly::SCREEN_REASSEMBLY_MAX_SHARDS;

/// UDP 数据报头的固定长度，单位字节。
///
/// 拆成常量而不是到处写字面量 18：接收端判断「够不够一个头」和发送端
/// 预留缓冲区都用它，任何一方改动都会在这里集中暴露。
///
/// 布局见模块文档：`0..16` 是路由与分片元数据，`16..18` 是第二段保留位。
/// 发送端必须把这两字节显式写成 0，否则调用方缓冲区里的残留字节会被
/// 原样发到线上，构成小范围信息泄露。
pub const SCREEN_UDP_HEADER_LEN: usize = 18;

/// 单个数据报里载荷的上限，单位字节。
///
/// 取值 1200 而不是常见网卡的 1500：公网链路普遍存在 PPPoE（1492）
/// 与各种隧道封装，1200 能躲开绝大多数路径 MTU 陷阱，避免 IP 分片。
/// IP 分片一旦发生，丢一片等于整包报废，FEC 也救不回来。
pub const SCREEN_UDP_MAX_PAYLOAD: usize = 1200;

/// 单个数据报的最大长度 = 头 + 载荷，单位字节。
pub const SCREEN_UDP_MAX_DATAGRAM_LEN: usize = SCREEN_UDP_HEADER_LEN + SCREEN_UDP_MAX_PAYLOAD;

/// 一帧最多能切成的分片数。
///
/// 直接取 [`SCREEN_REASSEMBLY_MAX_SHARDS`]（4080 片，即 16 个 255 片
/// FEC 块上限）：接收端重组器遇到 `frag_cnt > 4080` 会按
/// [`super::reassembly::ReassemblyError::TooManyShards`] 整帧拒收，所以
/// 发送端与协议文档都只能承诺到这个上限。
///
/// 单块小帧仍受 FEC 的 `k + m ≤ 255` 限制；超过单块上限的大帧前 n-1 块按
/// 224+31 固定档位、最后一块按变长档位切分，接收端按 ext 字段分块解码。
/// 这条上限同时挡住伪造的大 `frag_cnt`——不设限的话一个空包就能让对端
/// 预分配 65536 个槽位，构成内存放大。
pub const SCREEN_UDP_MAX_FRAGMENTS: usize = SCREEN_REASSEMBLY_MAX_SHARDS;

/// 标志位：本片属于一个 IDR（关键帧）。
///
/// 接收端据此判断「这一帧能不能当作解码起点」。
pub const SCREEN_UDP_FLAG_IDR: u8 = 0b0000_0001;

/// 标志位：本片是该帧的最后一片。
///
/// 当前接收端**不消费**这个位：重组器按 `frag_idx + 1 == frag_cnt` 判尾，
/// 收齐 `frag_cnt` 片即组帧，缺片走 30 ms 解码时限与 200 ms 丢弃窗口。
/// 本标志位仍然按规范置位，只用于抓包排障（一眼看出这一帧的尾巴在哪），
/// 不参与组帧。保留位定义是为了线上格式稳定，将来若要提前判尾不必改协议。
pub const SCREEN_UDP_FLAG_LAST_FRAG: u8 = 0b0000_0010;

/// 标志位：本片是重传片（NACK 之后补发）。
///
/// 统计丢包时要把重传片排除，否则会把重传量误算成新增流量。
pub const SCREEN_UDP_FLAG_RETRANSMIT: u8 = 0b0000_0100;

/// 标志位：本帧校验片数量（FEC 的 `m`）在 flags 中的起始位。
///
/// 动态扩片后一帧的 `k` 不再是 11 / 104 这两个固定值，接收端必须知道
/// `m` 才能从 `frag_cnt` 反推 `k = frag_cnt - m`。把 `m` 直接写进每个
/// 数据报的 flags，比另开一个头部字段省 1 字节，也不必引入版本协商：
/// 旧接收端用 `& 0b111` 取标志位，天然看不见这 5 位。
pub const SCREEN_UDP_FLAG_PARITY_SHIFT: u8 = 3;

/// 校验片数量的位掩码（flags bit3..7）。
///
/// 5 位可表达 0..=31，恰好覆盖 `FecProfile` 允许的全部 `m`（最大 31）。
pub const SCREEN_UDP_FLAG_PARITY_MASK: u8 = 0b1111_1000;

/// 校验片数量能写进 flags 的最大值。
///
/// 该上限同时约束 [`super::fec::FecProfile`] 的动态扩片结果：`m` 超过 31
/// 就没法在线上表达，接收端会按错的 `k` 解码。
pub const SCREEN_UDP_FLAG_PARITY_MAX: u8 = 31;

/// 所有已定义标志位的掩码；其余位保留，发送端必须写 0。
///
/// 注意这里必须包含 [`SCREEN_UDP_FLAG_PARITY_MASK`]：写入端与解析端共用
/// 同一个掩码，漏掉 parity 位会在 `write_to` 被抹掉、在 `parse` 被清零，
/// 编译期不会报错，只会表现为大帧在接收端解码失败。
pub const SCREEN_UDP_FLAG_KNOWN_MASK: u8 = SCREEN_UDP_FLAG_IDR
    | SCREEN_UDP_FLAG_LAST_FRAG
    | SCREEN_UDP_FLAG_RETRANSMIT
    | SCREEN_UDP_FLAG_PARITY_MASK;

/// `reserved` 字段中的扩展元数据位：本帧由 Agent 硬件编码器产出。
///
/// 复用原本「接收端忽略」的 `reserved` 低两位实现向后兼容：老接收端自动忽略，
/// 新接收端可准确识别硬编/软编，老发送端写 0 则解析为 `None`（未知）。
pub const SCREEN_UDP_META_ENCODER_HARDWARE: u16 = 0b0000_0001;

/// `reserved` 字段中的扩展元数据位：本帧由 Agent 软件编码器产出。
pub const SCREEN_UDP_META_ENCODER_SOFTWARE: u16 = 0b0000_0010;

/// `reserved` 字段已定义扩展位的掩码；高位保留位在写入时一律清零，防残留内存泄露。
pub const SCREEN_UDP_META_KNOWN_MASK: u16 =
    SCREEN_UDP_META_ENCODER_HARDWARE | SCREEN_UDP_META_ENCODER_SOFTWARE;

/// 18 字节头最后 2 字节 `ext` 中尾块数据片数 k 的位掩码（bit0..7）。
pub const SCREEN_UDP_EXT_TAIL_DATA_MASK: u16 = 0x00FF;

/// 18 字节头最后 2 字节 `ext` 中尾块校验片数 m 的位移（bit8..12）。
pub const SCREEN_UDP_EXT_TAIL_PARITY_SHIFT: u16 = 8;

/// 18 字节头最后 2 字节 `ext` 中尾块校验片数 m 的位掩码（5 位）。
pub const SCREEN_UDP_EXT_TAIL_PARITY_MASK: u16 = 0x1F00;

/// `ext` 字段已定义位的掩码；高位保留位写入时清零。
pub const SCREEN_UDP_EXT_KNOWN_MASK: u16 =
    SCREEN_UDP_EXT_TAIL_DATA_MASK | SCREEN_UDP_EXT_TAIL_PARITY_MASK;

/// 数据报类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ScreenUdpDatagramType {
    /// 视频分片：携带一段 H.264 Annex-B 字节。
    Data = 0,
    /// 选择性重传请求：告诉发送端「这几片没收到」。
    Nack = 1,
    /// 关键帧请求：参考链已断，请尽快出一个 IDR。
    IdrRequest = 2,
    /// 保活：10 秒一次，维持 NAT 映射与「agent 在线」判断。
    KeepAlive = 3,
}

impl ScreenUdpDatagramType {
    /// 从线上字节还原类型；未定义取值返回 `None`。
    ///
    /// 用 `Option` 而不是默认值：未知类型说明对端版本不匹配或链路被
    /// 注入垃圾，静默当成 `Data` 会把它喂给解码器。
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Data),
            1 => Some(Self::Nack),
            2 => Some(Self::IdrRequest),
            3 => Some(Self::KeepAlive),
            _ => None,
        }
    }

    /// 转成线上字节。
    pub const fn to_wire(self) -> u8 {
        self as u8
    }
}

impl fmt::Display for ScreenUdpDatagramType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Data => "data",
            Self::Nack => "nack",
            Self::IdrRequest => "idr_req",
            Self::KeepAlive => "keepalive",
        };
        f.write_str(name)
    }
}

/// 解析或构造数据报头时的错误。
///
/// 所有错误都是「本地数据坏了」，不是网络抖动：调用方拿到错误应当丢包
/// 并计一次协议错误，而不是重试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenUdpHeaderError {
    /// 缓冲区连一个头都装不下。
    TooShort {
        /// 实际收到的字节数。
        actual: usize,
    },
    /// 类型字节是未定义取值。
    UnknownType(u8),
    /// `frag_cnt` 为 0：一帧至少一片。
    ZeroFragmentCount,
    /// `frag_idx` 越界，必须满足 `frag_idx < frag_cnt`。
    FragmentIndexOutOfRange {
        /// 包头里写的分片下标。
        index: u16,
        /// 包头里写的分片总数。
        count: u16,
    },
    /// 载荷超过 [`SCREEN_UDP_MAX_PAYLOAD`]。
    PayloadTooLarge {
        /// 实际载荷长度。
        actual: usize,
    },
}

impl fmt::Display for ScreenUdpHeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { actual } => {
                write!(f, "udp datagram too short: {actual} < {SCREEN_UDP_HEADER_LEN}")
            }
            Self::UnknownType(value) => write!(f, "unknown udp datagram type: {value}"),
            Self::ZeroFragmentCount => f.write_str("fragment count must not be zero"),
            Self::FragmentIndexOutOfRange { index, count } => {
                write!(f, "fragment index {index} out of range for count {count}")
            }
            Self::PayloadTooLarge { actual } => {
                write!(f, "payload too large: {actual} > {SCREEN_UDP_MAX_PAYLOAD}")
            }
        }
    }
}

impl std::error::Error for ScreenUdpHeaderError {}

/// 已解析的 UDP 数据报头。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenUdpHeader {
    /// 数据报类型，决定载荷怎么解释。
    pub datagram_type: ScreenUdpDatagramType,
    /// 标志位，取值见 `SCREEN_UDP_FLAG_*` 常量。
    pub flags: u8,
    /// 保留字段；本实现始终写 0，读入后原样暴露以便排查对端实现。
    pub reserved: u16,
    /// agent 的会话标识，明文传输，用于查密钥表。
    pub agent_id: u32,
    /// 帧序号，同一会话内单调递增；与 `frag_idx` 一起构成 CTR 计数器。
    pub frame_seq: u32,
    /// 本片在该帧内的下标，从 0 开始。
    pub frag_idx: u16,
    /// 该帧被切成的总片数，至少为 1。
    pub frag_cnt: u16,
    /// 多 FEC 块尾块描述：低 8 位尾块数据片数 k，bit8..12 尾块校验片数 m。
    ///
    /// 0 表示旧格式（单块帧，或旧发送端固定的 255 片/块多块帧）；高位保留位
    /// 写入时清零。旧接收端完全忽略这 2 字节，因此对 ≤255 片的小帧零影响。
    pub reserved2: u16,
}

impl ScreenUdpHeader {
    /// 构造一个数据报头。
    ///
    /// 不做范围校验：`frag_idx < frag_cnt` 由 [`Self::write_to`] 与
    /// [`Self::parse`] 校验，构造点保持零开销。
    pub const fn new(
        datagram_type: ScreenUdpDatagramType,
        flags: u8,
        agent_id: u32,
        frame_seq: u32,
        frag_idx: u16,
        frag_cnt: u16,
    ) -> Self {
        Self {
            datagram_type,
            flags,
            reserved: 0,
            agent_id,
            frame_seq,
            frag_idx,
            frag_cnt,
            reserved2: 0,
        }
    }

    /// 该片是否属于关键帧。
    pub const fn is_idr(&self) -> bool {
        self.flags & SCREEN_UDP_FLAG_IDR != 0
    }

    /// 该片是否为所在帧的最后一片。
    ///
    /// 仅作诊断用途：重组器不读这个位，判尾靠 `frag_idx + 1 == frag_cnt`。
    pub const fn is_last_fragment(&self) -> bool {
        self.flags & SCREEN_UDP_FLAG_LAST_FRAG != 0
    }

    /// 该片是否为重传片。
    pub const fn is_retransmit(&self) -> bool {
        self.flags & SCREEN_UDP_FLAG_RETRANSMIT != 0
    }

    /// 本帧携带的校验片数量（FEC 的 `m`）。
    ///
    /// 返回 0 表示发送端是旧版本（未写 parity 位）。接收端此时只能按
    /// `frag_cnt` 反查固定的四组参数，遇到动态扩片的大帧会解不出来。
    pub const fn parity(&self) -> u8 {
        (self.flags & SCREEN_UDP_FLAG_PARITY_MASK) >> SCREEN_UDP_FLAG_PARITY_SHIFT
    }

    /// 返回一个附带校验片数量的新包头。
    ///
    /// 只在发送端使用。超过 31 的 `m` 会被截到 31：线上格式表达不了更大
    /// 的值，静默截断比发出一个高位溢出的错值更容易在对端暴露问题。
    pub const fn with_parity(self, parity: u8) -> Self {
        let clamped =
            if parity > SCREEN_UDP_FLAG_PARITY_MAX { SCREEN_UDP_FLAG_PARITY_MAX } else { parity };
        let flags = (self.flags & !SCREEN_UDP_FLAG_PARITY_MASK)
            | ((clamped << SCREEN_UDP_FLAG_PARITY_SHIFT) & SCREEN_UDP_FLAG_PARITY_MASK);
        Self {
            datagram_type: self.datagram_type,
            flags,
            reserved: self.reserved,
            agent_id: self.agent_id,
            frame_seq: self.frame_seq,
            frag_idx: self.frag_idx,
            frag_cnt: self.frag_cnt,
            reserved2: self.reserved2,
        }
    }

    /// 返回一个附带编码器硬/软编标记的新包头。
    pub const fn with_encoder_hardware(self, hardware: Option<bool>) -> Self {
        let cleared = self.reserved & !SCREEN_UDP_META_KNOWN_MASK;
        let bit = match hardware {
            Some(true) => SCREEN_UDP_META_ENCODER_HARDWARE,
            Some(false) => SCREEN_UDP_META_ENCODER_SOFTWARE,
            None => 0,
        };
        Self {
            datagram_type: self.datagram_type,
            flags: self.flags,
            reserved: cleared | bit,
            agent_id: self.agent_id,
            frame_seq: self.frame_seq,
            frag_idx: self.frag_idx,
            frag_cnt: self.frag_cnt,
            reserved2: self.reserved2,
        }
    }

    /// 读取包头里携带的编码器硬/软编标记；老发送端未置位时返回 `None`。
    pub const fn encoder_hardware(&self) -> Option<bool> {
        if self.reserved & SCREEN_UDP_META_ENCODER_HARDWARE != 0 {
            Some(true)
        } else if self.reserved & SCREEN_UDP_META_ENCODER_SOFTWARE != 0 {
            Some(false)
        } else {
            None
        }
    }

    /// 读取多 FEC 块尾块的 (数据片 k, 校验片 m)。
    ///
    /// 返回 `None` 表示 `reserved2` 为 0：单块帧或旧发送端固定的 255 片/块。
    pub const fn multi_block_tail_profile(&self) -> Option<(u8, u8)> {
        let data = (self.reserved2 & SCREEN_UDP_EXT_TAIL_DATA_MASK) as u8;
        let parity = ((self.reserved2 & SCREEN_UDP_EXT_TAIL_PARITY_MASK)
            >> SCREEN_UDP_EXT_TAIL_PARITY_SHIFT) as u8;
        if data == 0 || parity == 0 { None } else { Some((data, parity)) }
    }

    /// 返回一个附带多 FEC 块尾块档位的包头。
    ///
    /// `data_shards` 超过 8 位、`parity_shards` 超过 5 位会被掩码截断；调用方
    /// 只应传入合法的 `2..=224` / `2..=31`（由 FEC 档位常量保证）。
    pub const fn with_multi_block_tail(self, data_shards: u8, parity_shards: u8) -> Self {
        let raw = (data_shards as u16 & SCREEN_UDP_EXT_TAIL_DATA_MASK)
            | ((parity_shards as u16 & 0x1F) << SCREEN_UDP_EXT_TAIL_PARITY_SHIFT);
        Self { reserved2: raw, ..self }
    }

    /// 把包头写进固定长度的缓冲区。
    ///
    /// 返回 [`ScreenUdpHeaderError`] 而不是静默写坏：`frag_cnt == 0` 或
    /// `frag_idx >= frag_cnt` 是对端一定无法组帧的非法组合，越早炸越好。
    pub fn write_to(
        &self,
        out: &mut [u8; SCREEN_UDP_HEADER_LEN],
    ) -> Result<(), ScreenUdpHeaderError> {
        if self.frag_cnt == 0 {
            return Err(ScreenUdpHeaderError::ZeroFragmentCount);
        }
        if self.frag_idx >= self.frag_cnt {
            return Err(ScreenUdpHeaderError::FragmentIndexOutOfRange {
                index: self.frag_idx,
                count: self.frag_cnt,
            });
        }

        out[0] = self.datagram_type.to_wire();
        out[1] = self.flags & SCREEN_UDP_FLAG_KNOWN_MASK;
        out[2..4].copy_from_slice(&(self.reserved & SCREEN_UDP_META_KNOWN_MASK).to_be_bytes());
        out[4..8].copy_from_slice(&self.agent_id.to_be_bytes());
        out[8..12].copy_from_slice(&self.frame_seq.to_be_bytes());
        out[12..14].copy_from_slice(&self.frag_idx.to_be_bytes());
        out[14..16].copy_from_slice(&self.frag_cnt.to_be_bytes());
        // 16..18 多块尾块描述；未定义高位一律清零，避免残留字节泄露。
        out[16..18].copy_from_slice(&(self.reserved2 & SCREEN_UDP_EXT_KNOWN_MASK).to_be_bytes());
        Ok(())
    }

    /// 从数据报里解析包头，并把载荷原样切出来返回。
    ///
    /// 返回的载荷切片借用入参，调用方拿到后应立即解密，不要长期持有。
    pub fn parse(bytes: &[u8]) -> Result<(Self, &[u8]), ScreenUdpHeaderError> {
        if bytes.len() < SCREEN_UDP_HEADER_LEN {
            return Err(ScreenUdpHeaderError::TooShort { actual: bytes.len() });
        }

        let datagram_type = ScreenUdpDatagramType::from_wire(bytes[0])
            .ok_or(ScreenUdpHeaderError::UnknownType(bytes[0]))?;
        let flags = bytes[1] & SCREEN_UDP_FLAG_KNOWN_MASK;
        let reserved = u16::from_be_bytes([bytes[2], bytes[3]]);
        let agent_id = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let frame_seq = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let frag_idx = u16::from_be_bytes([bytes[12], bytes[13]]);
        let frag_cnt = u16::from_be_bytes([bytes[14], bytes[15]]);
        let reserved2 = u16::from_be_bytes([bytes[16], bytes[17]]) & SCREEN_UDP_EXT_KNOWN_MASK;
        let payload = &bytes[SCREEN_UDP_HEADER_LEN..];

        if frag_cnt == 0 {
            return Err(ScreenUdpHeaderError::ZeroFragmentCount);
        }
        if frag_idx >= frag_cnt {
            return Err(ScreenUdpHeaderError::FragmentIndexOutOfRange {
                index: frag_idx,
                count: frag_cnt,
            });
        }
        if payload.len() > SCREEN_UDP_MAX_PAYLOAD {
            return Err(ScreenUdpHeaderError::PayloadTooLarge { actual: payload.len() });
        }

        Ok((
            Self {
                datagram_type,
                flags,
                reserved,
                agent_id,
                frame_seq,
                frag_idx,
                frag_cnt,
                reserved2,
            },
            payload,
        ))
    }
}

/// 计算一帧切成多少片。
///
/// 空载荷返回 0（调用方不该发空帧，这里只是不让它除零）。
pub const fn fragment_count(payload_len: usize) -> usize {
    if payload_len == 0 {
        return 0;
    }
    payload_len.div_ceil(SCREEN_UDP_MAX_PAYLOAD)
}

/// 返回第 `index` 片在原始帧里的字节区间。
///
/// 越界返回 `None`，而不是 panic：分片数是算出来的，传错属于调用方 bug，
/// 但网络路径上不该因为一个坏下标把整个 agent 打崩。
pub const fn fragment_range(payload_len: usize, index: usize) -> Option<Range<usize>> {
    let count = fragment_count(payload_len);
    if index >= count {
        return None;
    }
    let start = index * SCREEN_UDP_MAX_PAYLOAD;
    let end = if start + SCREEN_UDP_MAX_PAYLOAD > payload_len {
        payload_len
    } else {
        start + SCREEN_UDP_MAX_PAYLOAD
    };
    Some(start..end)
}

/// 数据报类型在 IV 里占用的位数。
///
/// 当前只有 4 种类型（`Data` / `Nack` / `IdrRequest` / `KeepAlive`），
/// 2 位足够表达 0..=3。将来若要新增类型，必须同步加宽这里，
/// 否则新类型会与旧类型撞 IV。
const SCREEN_UDP_TYPE_BITS: u32 = 2;

/// 数据报类型在 IV 里的起始位。
///
/// 布局 = `frame_seq(bits 18..49) | type(bits 16..17) | frag_idx(bits 0..15)`。
/// `frag_idx` 是 u16，恰好占满 0..15；类型紧跟其后；帧序号从第 18 位起。
const SCREEN_UDP_TYPE_SHIFT: u32 = 16;

/// 帧序号在 IV 里的起始位。
const SCREEN_UDP_FRAME_SHIFT: u32 = SCREEN_UDP_TYPE_SHIFT + SCREEN_UDP_TYPE_BITS;

/// 计算 AES-256-CTR 的计数器值，按数据报类型做域分隔。
///
/// 位布局：`(frame_seq << 18) | (type << 16) | frag_idx`，三段互不重叠，
/// 共占 50 位，u64 绰绰有余。
///
/// 为什么必须带类型：早期版本只用 `(frame_seq << 16) | frag_idx`，而
/// keepalive / IDR 请求 / NACK 与数据帧共用同一套发送序号，
/// 于是「序号 N 的控制包」和「序号 N 数据帧的第 0 片」会算出同一个 IV。
/// CTR 模式下同一 IV 加密两段明文，两段密文异或即得两段明文的异或，
/// 等于把 keystream 复用给攻击者。把类型并进 IV 后，同类数据报之间的
/// 唯一性完全不变，跨类型则天然落在不同计数器上。
///
/// 类型在包头里是明文（偏移 0），收发两侧解析头之后都能算出一致的 IV，
/// 因此线上 18 字节头格式完全不用改，也不需要额外传递任何随机数。
///
/// 这个函数存在的唯一目的，是让「计数器唯一性」只有一个实现点：
/// CTR 模式下计数器重复等于把两段明文异或后公开，是这套传输里最致命的
/// 一类 bug。`frag_idx` 是 u16，天然小于 65536；只要同一类型下
/// `frame_seq` 在会话内单调递增，计数器就不会重复。调用方负责保证单调性。
pub const fn ctr_nonce_typed(
    datagram_type: ScreenUdpDatagramType,
    frame_seq: u32,
    frag_idx: u16,
) -> u64 {
    // 类型取值只有 2 位：即使调用方构造出越界值也不会污染帧序号所在的位段。
    let type_bits =
        ((datagram_type as u64) & ((1u64 << SCREEN_UDP_TYPE_BITS) - 1)) << SCREEN_UDP_TYPE_SHIFT;
    ((frame_seq as u64) << SCREEN_UDP_FRAME_SHIFT) | type_bits | (frag_idx as u64)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 造一个字段全非零的头，避免「默认值恰好正确」掩盖解析顺序错误。
    fn sample_header() -> ScreenUdpHeader {
        ScreenUdpHeader::new(
            ScreenUdpDatagramType::Data,
            SCREEN_UDP_FLAG_IDR | SCREEN_UDP_FLAG_LAST_FRAG,
            0x0A0B_0C0D,
            0x1122_3344,
            0x0102,
            0x0304,
        )
    }

    #[test]
    fn header_round_trips_through_bytes() {
        let header = sample_header();
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();

        let (parsed, payload) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed, header);
        assert!(payload.is_empty());
    }

    #[test]
    fn payload_is_returned_verbatim() {
        let header = sample_header();
        let mut datagram = Vec::new();
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        datagram.extend_from_slice(&buf);
        datagram.extend_from_slice(b"h264-slice");

        let (parsed, payload) = ScreenUdpHeader::parse(&datagram).unwrap();
        assert_eq!(parsed, header);
        assert_eq!(payload, b"h264-slice");
    }

    #[test]
    fn header_fields_are_little_endian_hazards() {
        // 逐个字段确认是大端：把 0x0102 写成小端会读成 0x0201。
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::Nack,
            0,
            0x0102_0304,
            0x0506_0708,
            0x0001,
            0x0002,
        );
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();

        assert_eq!(&buf[4..8], &[0x01, 0x02, 0x03, 0x04]);
        assert_eq!(&buf[8..12], &[0x05, 0x06, 0x07, 0x08]);
        assert_eq!(&buf[12..14], &[0x00, 0x01]);
        assert_eq!(&buf[14..16], &[0x00, 0x02]);
    }

    #[test]
    fn agent_id_is_readable_without_any_key() {
        // §4.1 的硬约束：接收端必须先读到 agent_id 才能查密钥表。
        let header = sample_header();
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();

        let plain_agent_id = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        assert_eq!(plain_agent_id, header.agent_id);
    }

    #[test]
    fn rejects_datagram_shorter_than_header() {
        let err = ScreenUdpHeader::parse(&[0u8; SCREEN_UDP_HEADER_LEN - 1]).unwrap_err();
        assert_eq!(err, ScreenUdpHeaderError::TooShort { actual: SCREEN_UDP_HEADER_LEN - 1 });
    }

    #[test]
    fn rejects_unknown_type_byte() {
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        sample_header().write_to(&mut buf).unwrap();
        buf[0] = 4;

        let err = ScreenUdpHeader::parse(&buf).unwrap_err();
        assert_eq!(err, ScreenUdpHeaderError::UnknownType(4));
    }

    #[test]
    fn rejects_zero_fragment_count() {
        let header = ScreenUdpHeader::new(ScreenUdpDatagramType::Data, 0, 1, 1, 0, 0);
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        assert_eq!(header.write_to(&mut buf), Err(ScreenUdpHeaderError::ZeroFragmentCount));
    }

    #[test]
    fn rejects_fragment_index_at_or_past_count() {
        let header = ScreenUdpHeader::new(ScreenUdpDatagramType::Data, 0, 1, 1, 3, 3);
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        assert_eq!(
            header.write_to(&mut buf),
            Err(ScreenUdpHeaderError::FragmentIndexOutOfRange { index: 3, count: 3 })
        );
    }

    #[test]
    fn rejects_payload_over_limit() {
        let mut datagram = vec![0u8; SCREEN_UDP_HEADER_LEN];
        // 先写一个合法头，再把载荷塞到超限。
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        sample_header().write_to(&mut buf).unwrap();
        datagram[..SCREEN_UDP_HEADER_LEN].copy_from_slice(&buf);
        datagram.extend(std::iter::repeat_n(0u8, SCREEN_UDP_MAX_PAYLOAD + 1));

        let err = ScreenUdpHeader::parse(&datagram).unwrap_err();
        assert_eq!(
            err,
            ScreenUdpHeaderError::PayloadTooLarge { actual: SCREEN_UDP_MAX_PAYLOAD + 1 }
        );
    }

    #[test]
    fn trailing_reserved_bytes_are_zeroed() {
        // 缓冲区先填 0xFF，模拟调用方复用了未清零的栈/堆内存。
        // 默认包头 ext=0 时 16..18 必须写 0，否则残留字节会被原样发到线上。
        let mut buf = [0xFFu8; SCREEN_UDP_HEADER_LEN];
        sample_header().write_to(&mut buf).unwrap();
        assert_eq!(&buf[16..18], &[0, 0]);
    }

    #[test]
    fn multi_block_tail_descriptor_roundtrips_and_masks_unknown_bits() {
        let header = sample_header().with_multi_block_tail(42, 6).with_parity(6);
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        let (parsed, _) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed.multi_block_tail_profile(), Some((42, 6)));
        assert_eq!(parsed.parity(), 6);

        // 高位保留位不得写上线。
        let mut dirty = header;
        dirty.reserved2 = 0xFFFF;
        dirty.write_to(&mut buf).unwrap();
        let (parsed, _) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed.reserved2, SCREEN_UDP_EXT_KNOWN_MASK);
        assert_eq!(parsed.multi_block_tail_profile(), Some((255, 31)));
    }

    #[test]
    fn reserved_field_masks_out_unknown_bits_and_preserves_encoder_meta() {
        let mut header = sample_header();
        header.reserved = !SCREEN_UDP_META_KNOWN_MASK;
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        assert_eq!(&buf[2..4], &[0, 0]);

        let hw_header = sample_header().with_encoder_hardware(Some(true));
        hw_header.write_to(&mut buf).unwrap();
        let (parsed, _) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed.encoder_hardware(), Some(true));

        let sw_header = sample_header().with_encoder_hardware(Some(false));
        sw_header.write_to(&mut buf).unwrap();
        let (parsed, _) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed.encoder_hardware(), Some(false));
    }

    #[test]
    fn unknown_flag_bits_are_masked_off_on_write() {
        let header = ScreenUdpHeader::new(ScreenUdpDatagramType::Data, 0xFF, 1, 1, 0, 1);
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        assert_eq!(buf[1], SCREEN_UDP_FLAG_KNOWN_MASK);
    }

    #[test]
    fn flag_helpers_match_bits() {
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::Data,
            SCREEN_UDP_FLAG_IDR | SCREEN_UDP_FLAG_RETRANSMIT,
            1,
            1,
            0,
            1,
        );
        assert!(header.is_idr());
        assert!(!header.is_last_fragment());
        assert!(header.is_retransmit());
    }

    #[test]
    fn fragment_count_matches_ceiling_division() {
        assert_eq!(fragment_count(0), 0);
        assert_eq!(fragment_count(1), 1);
        assert_eq!(fragment_count(SCREEN_UDP_MAX_PAYLOAD), 1);
        assert_eq!(fragment_count(SCREEN_UDP_MAX_PAYLOAD + 1), 2);
        // 一个典型 IDR（约 124 KiB）应切成 104 片，与 §4.3 的 RS(104,21) 对齐。
        assert_eq!(fragment_count(124_328), 104);
    }

    #[test]
    fn fragment_ranges_tile_the_frame_without_gaps() {
        let len = SCREEN_UDP_MAX_PAYLOAD * 2 + 7;
        let mut cursor = 0usize;
        let mut pieces = 0usize;
        while let Some(range) = fragment_range(len, pieces) {
            assert_eq!(range.start, cursor);
            assert!(range.end > range.start);
            cursor = range.end;
            pieces += 1;
        }
        assert_eq!(cursor, len);
        assert_eq!(pieces, fragment_count(len));
    }

    #[test]
    fn fragment_range_rejects_out_of_bounds() {
        assert!(fragment_range(10, 1).is_none());
        assert!(fragment_range(0, 0).is_none());
    }

    #[test]
    fn ctr_nonce_is_unique_across_frame_and_fragment() {
        let data = ScreenUdpDatagramType::Data;
        assert_ne!(ctr_nonce_typed(data, 0, 0), ctr_nonce_typed(data, 1, 0));
        assert_ne!(ctr_nonce_typed(data, 0, 0), ctr_nonce_typed(data, 0, 1));
        // 相邻帧的首片与上一帧的末片不能撞车：这正是把 frame_seq 左移 18 位的意义。
        assert_ne!(ctr_nonce_typed(data, 1, 0), ctr_nonce_typed(data, 0, 65_535));
        // 布局钉住：帧序号左移 18，类型左移 16，片号占低 16 位。
        assert_eq!(ctr_nonce_typed(data, 1, 2), 0x0004_0002);
    }

    /// 同一序号下，四种类型必须落在不同计数器上。
    ///
    /// 这是修复「控制包与数据帧首片共用 IV」这个 keystream 复用缺陷的
    /// 回归测试：任何一处把类型从 IV 里去掉，这里立刻红。
    #[test]
    fn ctr_nonce_separates_datagram_types() {
        let types = [
            ScreenUdpDatagramType::Data,
            ScreenUdpDatagramType::Nack,
            ScreenUdpDatagramType::IdrRequest,
            ScreenUdpDatagramType::KeepAlive,
        ];
        let mut seen = std::collections::HashSet::new();
        for datagram_type in types {
            for frame_seq in [0u32, 1, 7, u32::MAX] {
                for frag_idx in [0u16, 1, u16::MAX] {
                    assert!(
                        seen.insert(ctr_nonce_typed(datagram_type, frame_seq, frag_idx)),
                        "类型 {datagram_type:?} 在 {frame_seq}/{frag_idx} 上与其他组合撞了计数器"
                    );
                }
            }
        }
        assert_eq!(seen.len(), types.len() * 4 * 3);
    }

    #[test]
    fn datagram_type_round_trips() {
        for value in 0u8..=3 {
            let parsed = ScreenUdpDatagramType::from_wire(value).unwrap();
            assert_eq!(parsed.to_wire(), value);
        }
        assert_eq!(ScreenUdpDatagramType::from_wire(4), None);
        assert_eq!(ScreenUdpDatagramType::from_wire(255), None);
    }

    #[test]
    fn parse_empty_slice_returns_too_short_without_panicking() {
        // 空输入是最极端的截断：必须走错误分支，不能越界读。
        let err = ScreenUdpHeader::parse(&[]).unwrap_err();
        assert_eq!(err, ScreenUdpHeaderError::TooShort { actual: 0 });
    }

    #[test]
    fn parse_accepts_payload_exactly_at_limit() {
        // 18 + 1200 = 1218 字节是允许的最大数据报；多 1 字节才拒绝。
        let mut datagram = vec![0u8; SCREEN_UDP_HEADER_LEN];
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        sample_header().write_to(&mut buf).unwrap();
        datagram[..SCREEN_UDP_HEADER_LEN].copy_from_slice(&buf);
        datagram.extend(std::iter::repeat_n(0x5Au8, SCREEN_UDP_MAX_PAYLOAD));

        let (parsed, payload) = ScreenUdpHeader::parse(&datagram).unwrap();
        assert_eq!(parsed, sample_header());
        assert_eq!(payload.len(), SCREEN_UDP_MAX_PAYLOAD);
        assert_eq!(datagram.len(), SCREEN_UDP_MAX_DATAGRAM_LEN);
    }

    #[test]
    fn fragment_count_limit_matches_reassembler_cap() {
        // 协议层承诺的单帧上限必须等于重组器的真实上限：超出的帧对端会整帧丢弃，
        // 发送端如果按更大的值切片就是在制造无效流量。
        assert_eq!(SCREEN_UDP_MAX_FRAGMENTS, SCREEN_REASSEMBLY_MAX_SHARDS);
        // 边界：正好达到上限的帧头仍然合法（frag_cnt 最多表达到 u16::MAX）。
        let max_shards = u16::try_from(SCREEN_UDP_MAX_FRAGMENTS).unwrap();
        let header =
            ScreenUdpHeader::new(ScreenUdpDatagramType::Data, 0, 1, 1, max_shards - 1, max_shards);
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        let (parsed, _) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed.frag_cnt, max_shards);
    }

    #[test]
    fn parity_bits_round_trip_through_wire() {
        // 29 是 Specter 大 IDR 动态扩片后真实的 m；写读一轮必须原样回来，
        // 且不能破坏低三位的 IDR / 末片 / 重传标志。
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::Data,
            SCREEN_UDP_FLAG_IDR | SCREEN_UDP_FLAG_LAST_FRAG,
            1,
            1,
            169,
            170,
        )
        .with_parity(29);
        assert_eq!(header.parity(), 29);
        assert!(header.is_idr());
        assert!(header.is_last_fragment());

        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        // flags = IDR(bit0) | LAST(bit1) | 29 << 3 = 0b0000_1110_1011 = 0xEB。
        assert_eq!(buf[1], 0xEB);
        let (parsed, _) = ScreenUdpHeader::parse(&buf).unwrap();
        assert_eq!(parsed, header);
        assert_eq!(parsed.parity(), 29);
    }

    #[test]
    fn parity_above_max_is_clamped() {
        // bit3..7 只有 5 位：40 和 255 都必须截到 31，不能溢出到低三位。
        let base =
            ScreenUdpHeader::new(ScreenUdpDatagramType::Data, SCREEN_UDP_FLAG_IDR, 1, 1, 0, 1);
        assert_eq!(base.with_parity(40).parity(), SCREEN_UDP_FLAG_PARITY_MAX);
        let clamped = base.with_parity(255);
        assert_eq!(clamped.parity(), SCREEN_UDP_FLAG_PARITY_MAX);
        assert!(clamped.is_idr());
        assert!(!clamped.is_last_fragment());
        assert!(!clamped.is_retransmit());
    }

    #[test]
    fn legacy_receiver_mask_ignores_parity() {
        // 旧接收端只取 flags & 0b111；新发送端写入的 parity 位在它眼里
        // 必须"看起来不存在"，否则旧版本会把大帧误判成别的标志。
        let header = ScreenUdpHeader::new(
            ScreenUdpDatagramType::Data,
            SCREEN_UDP_FLAG_IDR | SCREEN_UDP_FLAG_RETRANSMIT,
            1,
            1,
            0,
            1,
        )
        .with_parity(29);
        let mut buf = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut buf).unwrap();
        assert_eq!(buf[1] & 0b0000_0111, SCREEN_UDP_FLAG_IDR | SCREEN_UDP_FLAG_RETRANSMIT);
    }
}
