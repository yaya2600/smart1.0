//! SmartLink 屏幕 FEC（Reed-Solomon 系统码，仅纠删）。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §4.3（U3）。
//!
//! ## 为什么自己写
//!
//! 文档原计划用 `reed-solomon-erasure`。这里改为内置实现，理由有三：
//! 1. 该依赖只提供「等长分片编码/解码」，我们还需要「帧长前缀 + 裁剪」这一层，
//!    本来就要包一层；真正复用的只有几百行 GF(256) 运算。
//! 2. 载荷（specter / phantom）对体积敏感，多链一个 crate 多一份审计面。
//! 3. 只需要**纠删**（UDP 校验和保证收到的包内容正确，只有「丢」没有「错」），
//!    不需要纠错，数学量小很多。
//!
//! ## 编码方式
//!
//! 采用「系统码 + Cauchy 矩阵」：
//! - 前 `k` 片是明文分片原样（系统码），接收端收齐数据片时零运算直接拼；
//! - 后 `m` 片是校验片，第 `p` 个校验片的系数是 `1 / (p ^ (m + j))`。
//!
//! Cauchy 矩阵的性质是**任意 `k` 行都可逆**，所以「任意丢 `m` 片」都能恢复。
//! 这一点比 Vandermonde 更省心：不需要再做行变换求系统形式。
//!
//! ## 约束
//!
//! - `k + m ≤ 255`：GF(256) 里去掉 0 只剩 255 个可用元素，Cauchy 需要
//!   `x` 与 `y` 两组互不相同且互不相交。
//! - 单片长度 ≤ [`SCREEN_UDP_MAX_PAYLOAD`]：一片一个数据报，超过就要 IP 分片。
//! - 顺序固定：明文分片 → FEC 编码 → AES-256-GCM 逐包（头作 AAD）→ UDP。反过来接收端
//!   没法做 FEC 解码（校验片是明文线性组合，加密后线性关系被破坏）。
//! - 发送顺序按分片下标升序：校验片紧跟数据片落在同一个突发里，
//!   否则「零往返恢复」就变成了要等一个 RTT。

use std::sync::OnceLock;

use super::udp_header::SCREEN_UDP_MAX_PAYLOAD;

/// GF(256) 的本原多项式 `x^8 + x^4 + x^3 + x^2 + 1`（0x11D）。
///
/// 与 AES 用的 0x11B 不同：0x11D 在经典 RS 实现里更常见，且 2 是本原元，
/// 指数表可以简单地用 `x <<= 1` 生成。
const GF_PRIMITIVE_POLYNOMIAL: u32 = 0x011D;

/// 帧长前缀占用的字节数：明文帧前面加一个 u32 大端长度。
///
/// 分片是按固定长度切分的，最后一片会被 0 填充；接收端必须知道原始长度
/// 才能裁掉填充。把长度放在第 0 片开头，即使第 0 片丢了也能被 FEC 恢复。
const FRAME_LENGTH_PREFIX_LEN: usize = 4;

/// 动态扩片时校验片数量的下限。
///
/// 即使链路估计为 0 丢包也不能低于 2 片：公网 UDP 的单帧突发丢两片是
/// 常态，少于 2 片的冗余等于没有冗余。
const FEC_DYNAMIC_MIN_PARITY: usize = 2;

/// 动态扩片时校验片数量的上限。
///
/// 必须与 `SCREEN_UDP_FLAG_PARITY_MAX` 一致（flags bit3..7 只有 5 位）：
/// 超过 31 的 `m` 无法在线上表达，接收端会按错的 `k` 解码。
const FEC_DYNAMIC_MAX_PARITY: usize = 31;

/// GF(256) 允许的总片数硬上限（`k + m <= 255`）。
///
/// 与接收端重组器的防内存放大上限不是同一个约束：单块最多 255 片，
/// 超过这个大小的大帧按 [`FEC_MULTI_BLOCK_TOTAL_SHARDS`] 切成多个 FEC 块。
pub(crate) const FEC_MAX_TOTAL_SHARDS: usize = 255;

/// 多 FEC 块大帧：每块的数据片数。
///
/// 取 224 后固定校验片 31（`k + m = 255`），任意帧类型/冗余档位下都
/// 不会触发 `FecProfile::fit` 的缩片逻辑；224 × 1200 B 扣除 4 字节帧长前缀
/// 就是单块最大原始帧字节数。
pub const FEC_MULTI_BLOCK_DATA_SHARDS: usize = 224;

/// 多 FEC 块大帧：每块的校验片数（与 flags bit3..7 上限一致）。
pub const FEC_MULTI_BLOCK_PARITY_SHARDS: usize = 31;

/// 多 FEC 块大帧：每块的总片数（数据片 + 校验片）。
///
/// 前 n-1 块按该固定档位切分；最后一块按 [`multi_block_profile_for_chunk`]
/// 取变长档位（完整尾块仍等于 255 片），UDP 头 reserved2 携带尾块档位。
pub const FEC_MULTI_BLOCK_TOTAL_SHARDS: usize =
    FEC_MULTI_BLOCK_DATA_SHARDS + FEC_MULTI_BLOCK_PARITY_SHARDS;

/// 多 FEC 块大帧：最多允许的块数。
///
/// 16 块上限：前 15 块固定 255 片，最后一块按实际长度用变长档位（见
/// [`multi_block_profile_for_chunk`]），最大约 4.3 MiB 原始帧，覆盖 4K
/// 高复杂度 IDR；同时与重组/发件箱上限保持一致。
pub const FEC_MULTI_BLOCK_MAX_BLOCKS: usize = 16;

/// 多 FEC 块大帧：单块最大原始帧字节数。
///
/// `encode` 会在明文前加 4 字节帧长前缀；按 224 片 × 1200 字节反推
/// 原始负载上限，保证最后一片也不会超过 [`SCREEN_UDP_MAX_PAYLOAD`]。
pub const FEC_MULTI_BLOCK_MAX_RAW_BYTES: usize =
    FEC_MULTI_BLOCK_DATA_SHARDS * SCREEN_UDP_MAX_PAYLOAD - FRAME_LENGTH_PREFIX_LEN;

/// 多 FEC 块大帧完整块固定使用的 FEC 参数。
pub const fn multi_block_profile() -> FecProfile {
    FecProfile {
        data_shards: FEC_MULTI_BLOCK_DATA_SHARDS,
        parity_shards: FEC_MULTI_BLOCK_PARITY_SHARDS,
    }
}

/// 多 FEC 块大帧最后一块使用的变长参数。
///
/// 按 `ceil((4 + chunk_len) / 1200)` 选数据片数，保证单片仍不超过 1200 B，
/// 校验片数按完整块 31/224 的冗余比例折算并夹在 2..=31；小尾块不再固定
/// 补满 255 片（例如 12 KiB 尾块从 255 包降到约 13 包）。
pub fn multi_block_profile_for_chunk(chunk_len: usize) -> FecProfile {
    let payload_len = FRAME_LENGTH_PREFIX_LEN.saturating_add(chunk_len);
    let data_shards =
        payload_len.div_ceil(SCREEN_UDP_MAX_PAYLOAD).clamp(1, FEC_MULTI_BLOCK_DATA_SHARDS);
    let parity_shards = data_shards
        .saturating_mul(FEC_MULTI_BLOCK_PARITY_SHARDS)
        .div_ceil(FEC_MULTI_BLOCK_DATA_SHARDS)
        .clamp(FEC_DYNAMIC_MIN_PARITY, FEC_MULTI_BLOCK_PARITY_SHARDS);
    FecProfile { data_shards, parity_shards }
}

/// 一份 FEC 参数：`k` 个数据片 + `m` 个校验片。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FecProfile {
    /// 数据片数量（系统码里对应明文分片）。
    pub data_shards: usize,
    /// 校验片数量，也就是「任意丢多少片还能恢复」的上限。
    pub parity_shards: usize,
}

impl FecProfile {
    /// P 帧默认参数：RS(11,2)，可恢复任意 2 片，带宽代价 +18%。
    pub const fn p_frame() -> Self {
        Self { data_shards: 11, parity_shards: 2 }
    }

    /// P 帧加冗余参数：RS(11,3)，带宽代价 +27%。
    pub const fn p_frame_aggressive() -> Self {
        Self { data_shards: 11, parity_shards: 3 }
    }

    /// I 帧默认参数：RS(104,21)，可恢复任意 21 片，带宽代价 +20%。
    pub const fn i_frame() -> Self {
        Self { data_shards: 104, parity_shards: 21 }
    }

    /// I 帧加冗余参数：RS(104,31)，带宽代价 +30%。
    pub const fn i_frame_aggressive() -> Self {
        Self { data_shards: 104, parity_shards: 31 }
    }

    /// 按帧类型与丢包状态选参数。
    pub fn select(is_idr: bool, aggressive: bool) -> Self {
        match (is_idr, aggressive) {
            (true, false) => Self::i_frame(),
            (true, true) => Self::i_frame_aggressive(),
            (false, false) => Self::p_frame(),
            (false, true) => Self::p_frame_aggressive(),
        }
    }

    /// 按帧长选参数：小帧紧凑分片减少 UDP 包数，大帧按 1200 B/片动态扩数据片。
    ///
    /// 接收端通过 UDP 头 `flags` bit3..7 的 `parity` 与 `frag_cnt` 还原任意
    /// `(k, m)`（`parity == 0` 仍兼容旧 13/125 固定档位），因此：
    /// 1. 小帧不再强制填满 11 或 104 个数据片：2 KiB P 帧从 13 包压到 4 包，
    ///    15 KiB I 帧从 125 包压到 16 包，60/90 fps 下大幅减少内核收发与加解密开销；
    /// 2. 刚好落满 `legacy.data_shards` 时直接复用原档位；
    /// 3. 超过 `legacy.data_shards * 1200` 时动态扩片，受 GF(256) 的 255 片硬上限约束。
    pub fn fit(is_idr: bool, aggressive: bool, frame_len: usize) -> Self {
        let legacy = Self::select(is_idr, aggressive);
        let payload_len = FRAME_LENGTH_PREFIX_LEN.saturating_add(frame_len);
        // 至少 1 片：空帧不该走到这里的除零。
        let needed_data = payload_len.div_ceil(SCREEN_UDP_MAX_PAYLOAD).max(1);

        if needed_data < legacy.data_shards {
            let parity_shards = if is_idr {
                needed_data
                    .saturating_mul(legacy.overhead_permille())
                    .div_ceil(1000)
                    .clamp(FEC_DYNAMIC_MIN_PARITY, legacy.parity_shards)
            } else {
                legacy.parity_shards
            };
            return Self { data_shards: needed_data, parity_shards };
        }
        if needed_data == legacy.data_shards {
            return legacy;
        }

        let mut data_shards = needed_data;
        let mut parity_shards = data_shards
            .saturating_mul(legacy.overhead_permille())
            .div_ceil(1000)
            .clamp(FEC_DYNAMIC_MIN_PARITY, FEC_DYNAMIC_MAX_PARITY);
        // GF(256) 只允许 k + m <= 255。超限时先牺牲冗余、把校验片降到下限，
        // 再缩数据片：数据片决定单片长度，先缩数据片会把本来放得下的大帧
        // 误判成 FrameTooLarge（3440x1440 的 IDR 就栽在这里）。
        let overflow = (data_shards + parity_shards).saturating_sub(FEC_MAX_TOTAL_SHARDS);
        if overflow > 0 {
            let parity_cut = overflow.min(parity_shards - FEC_DYNAMIC_MIN_PARITY);
            parity_shards -= parity_cut;
            // 校验片已到下限仍放不下时，只能缩数据片，让 encode 以
            // FrameTooLarge 明确失败，而不是发出一个对端无法解码的参数。
            data_shards = data_shards.saturating_sub(overflow - parity_cut);
        }
        Self { data_shards, parity_shards }
    }

    /// 数据片 + 校验片的总数，也是一帧要发多少个数据报。
    pub const fn total_shards(&self) -> usize {
        self.data_shards + self.parity_shards
    }

    /// 校验片带来的带宽代价，千分比。
    ///
    /// 用整数千分比而不是浮点：日志与阈值比较都不需要浮点精度，
    /// 整数可以在不同平台得到完全一致的结果。
    pub const fn overhead_permille(&self) -> usize {
        if self.data_shards == 0 {
            return 0;
        }
        self.parity_shards * 1000 / self.data_shards
    }

    /// 参数是否合法。
    pub fn validate(&self) -> Result<(), FecError> {
        if self.data_shards == 0 || self.parity_shards == 0 || self.total_shards() > 255 {
            return Err(FecError::InvalidProfile {
                data_shards: self.data_shards,
                parity_shards: self.parity_shards,
            });
        }
        Ok(())
    }
}

/// FEC 编解码错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FecError {
    /// 参数越界：数据片或校验片为 0，或总数超过 255。
    InvalidProfile {
        /// 数据片数量。
        data_shards: usize,
        /// 校验片数量。
        parity_shards: usize,
    },
    /// 一帧太大，切出来的单片超过数据报载荷上限。
    FrameTooLarge {
        /// 原始帧长度。
        frame_len: usize,
        /// 算出来的单片长度。
        shard_size: usize,
    },
    /// 大帧切分成多块后块数超过上限（约 4.3 MiB）。
    FrameTooManyBlocks {
        /// 原始帧长度。
        frame_len: usize,
        /// 需要的 FEC 块数。
        blocks: usize,
        /// 允许的最大块数。
        max_blocks: usize,
    },
    /// 接收端收到的多块帧总分片数不是 255 的整数倍，或块数超限。
    InvalidMultiBlockShardCount {
        /// 声明的总分片数。
        shard_cnt: usize,
    },
    /// 传入的分片数量与参数不符。
    ShardCountMismatch {
        /// 参数要求的分片数。
        expected: usize,
        /// 实际传入的分片数。
        got: usize,
    },
    /// 某个分片比已记录的单片长度还长，说明数据被篡改或协议版本不符。
    ShardTooLarge {
        /// 分片下标。
        index: usize,
        /// 该分片长度。
        len: usize,
        /// 已记录的单片长度。
        shard_size: usize,
    },
    /// 可用分片不足，无法恢复缺失数据片。
    NotEnoughShards {
        /// 缺失的数据片数量。
        needed: usize,
        /// 可用校验片数量。
        received: usize,
    },
    /// 需要求逆的矩阵奇异；正常情况下不会发生，出现即说明参数非法。
    MatrixSingular {
        /// 需要求逆的矩阵阶数。
        size: usize,
    },
    /// 恢复出来的帧长字段不合法。
    BadFrameLength {
        /// 帧长前缀里声明的长度。
        declared: usize,
        /// 数据片总容量。
        capacity: usize,
    },
}

impl std::fmt::Display for FecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidProfile { data_shards, parity_shards } => write!(
                f,
                "invalid fec profile: data={data_shards} parity={parity_shards} (sum must be 1..=255)"
            ),
            Self::FrameTooLarge { frame_len, shard_size } => write!(
                f,
                "frame {frame_len} bytes splits into {shard_size}-byte shards, over {SCREEN_UDP_MAX_PAYLOAD}"
            ),
            Self::FrameTooManyBlocks { frame_len, blocks, max_blocks } => write!(
                f,
                "frame {frame_len} bytes needs {blocks} fec blocks, over max {max_blocks}"
            ),
            Self::InvalidMultiBlockShardCount { shard_cnt } => {
                write!(f, "multi-block frame shard count {shard_cnt} is not a valid block multiple")
            }
            Self::ShardCountMismatch { expected, got } => {
                write!(f, "shard count mismatch: expected {expected}, got {got}")
            }
            Self::ShardTooLarge { index, len, shard_size } => {
                write!(f, "shard {index} is {len} bytes, over recorded shard size {shard_size}")
            }
            Self::NotEnoughShards { needed, received } => {
                write!(f, "need {needed} parity shards to recover, only {received} available")
            }
            Self::MatrixSingular { size } => write!(f, "fec matrix of size {size} is singular"),
            Self::BadFrameLength { declared, capacity } => {
                write!(f, "declared frame length {declared} exceeds capacity {capacity}")
            }
        }
    }
}

impl std::error::Error for FecError {}

/// 预计算的 GF(256) 指数/对数表。
///
/// 表在首次使用时构建（255 次乘法），之后只读。用 `OnceLock` 而不是
/// `static mut`：workspace 层 `forbid(unsafe_code)`，且并发首访也安全。
struct GfTables {
    /// 指数表，长度 512：后半段是前半段的重复，省掉乘法时的取模。
    exp: [u8; 512],
    /// 对数表；`log[0]` 无定义，保留 0 且永不被读取。
    log: [u8; 256],
}

/// 全局只读的 GF(256) 表。
static GF_TABLES: OnceLock<GfTables> = OnceLock::new();

/// 取 GF(256) 表，首次调用时构建。
fn gf_tables() -> &'static GfTables {
    GF_TABLES.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];

        // 从 x=1 开始逐次乘 2（即左移一位，溢出时对本原多项式取模）。
        let mut x: u32 = 1;
        // 前 255 项是 1..=255 的完整循环；用迭代器而不是下标，避免
        // clippy::needless_range_loop 且表达「逐个填入指数表」的原意。
        for (power, slot) in exp.iter_mut().take(255).enumerate() {
            *slot = x as u8;
            log[x as usize] = power as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= GF_PRIMITIVE_POLYNOMIAL;
            }
        }
        // 后半段复制前半段：`exp[log[a] + log[b]]` 最大到 254+254=508，
        // 不重复就得每次判断溢出，重复一遍更省指令。
        for i in 0..255usize {
            exp[i + 255] = exp[i];
        }

        GfTables { exp, log }
    })
}

/// GF(256) 乘法。
#[inline]
fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let tables = gf_tables();
    let sum = usize::from(tables.log[a as usize]) + usize::from(tables.log[b as usize]);
    tables.exp[sum]
}

/// GF(256) 加法就是异或。
#[inline]
const fn gf_add(a: u8, b: u8) -> u8 {
    a ^ b
}

/// GF(256) 乘法逆元；`value` 必须非 0。
#[inline]
fn gf_inv(value: u8) -> u8 {
    debug_assert!(value != 0, "GF(256) inverse of zero is undefined");
    let tables = gf_tables();
    let log = usize::from(tables.log[value as usize]);
    tables.exp[255 - log]
}

/// Cauchy 矩阵的系数：`1 / (parity_index ^ (parity_shards + data_index))`。
///
/// `parity_index` 取 `0..m`，`data_index` 取 `0..k`，两组取值用 `m` 错开，
/// 因此异或结果恒非 0（两个不同元素相加不会得 0），求逆安全。
#[inline]
fn cauchy_coefficient(parity_index: usize, data_index: usize, parity_shards: usize) -> u8 {
    let x = parity_index as u8;
    let y = (parity_shards + data_index) as u8;
    gf_inv(gf_add(x, y))
}

/// 编码结果：一条帧被切成 `k + m` 片，每片长度都是 `shard_size`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FecEncoded {
    /// 使用的参数。
    pub profile: FecProfile,
    /// 每片长度，末片已用 0 补齐到这个长度。
    pub shard_size: usize,
    /// 原始帧长度（不含帧长前缀）。
    pub frame_len: usize,
    /// 全部分片：前 `k` 片是明文分片，后 `m` 片是校验片。
    pub shards: Vec<Vec<u8>>,
}

impl FecEncoded {
    /// 一帧要发多少个数据报。
    pub fn datagram_count(&self) -> usize {
        self.shards.len()
    }

    /// 取第 `index` 片；越界返回 `None`。
    pub fn shard(&self, index: usize) -> Option<&[u8]> {
        self.shards.get(index).map(Vec::as_slice)
    }
}

/// 把一帧明文编码成 `k + m` 个等长分片。
///
/// 编码顺序固定：先放 `k` 个数据片，再放 `m` 个校验片。发送端必须按
/// 下标升序逐个发出，让校验片紧跟数据片落在同一个突发里；否则丢包突发
/// 会把校验片一起吞掉，FEC 就等于没做。
pub fn encode(profile: FecProfile, frame: &[u8]) -> Result<FecEncoded, FecError> {
    profile.validate()?;

    let data_shards = profile.data_shards;
    let parity_shards = profile.parity_shards;
    let payload_len = FRAME_LENGTH_PREFIX_LEN + frame.len();
    // 向上取整：即使只有 1 字节也要占满一片。
    let shard_size = payload_len.div_ceil(data_shards);
    if shard_size > SCREEN_UDP_MAX_PAYLOAD {
        return Err(FecError::FrameTooLarge { frame_len: frame.len(), shard_size });
    }

    // 拼接「帧长前缀 + 明文」，再按 shard_size 切分并补 0。
    let mut padded = vec![0u8; shard_size * data_shards];
    let declared_len = u32::try_from(frame.len())
        .map_err(|_| FecError::FrameTooLarge { frame_len: frame.len(), shard_size })?;
    padded[..FRAME_LENGTH_PREFIX_LEN].copy_from_slice(&declared_len.to_be_bytes());
    padded[FRAME_LENGTH_PREFIX_LEN..payload_len].copy_from_slice(frame);

    let mut shards: Vec<Vec<u8>> = padded.chunks_exact(shard_size).map(<[u8]>::to_vec).collect();
    debug_assert_eq!(shards.len(), data_shards);

    // 逐行算校验片：第 p 行 = 对每个数据片乘上 Cauchy 系数再异或。
    for parity_index in 0..parity_shards {
        let mut parity = vec![0u8; shard_size];
        // 必须只遍历前 data_shards 片：shards 在循环尾会 push 校验片，
        // 不 take 就会让第 2 个校验片把已生成的校验片当成数据片再混一次。
        for (data_index, shard) in shards.iter().take(data_shards).enumerate() {
            let coefficient = cauchy_coefficient(parity_index, data_index, parity_shards);
            if coefficient == 0 {
                continue;
            }
            if coefficient == 1 {
                // 系数为 1 时乘法可省，直接异或。
                xor_into(&mut parity, shard);
            } else {
                xor_scaled_into(&mut parity, shard, coefficient);
            }
        }
        shards.push(parity);
    }

    Ok(FecEncoded { profile, shard_size, frame_len: frame.len(), shards })
}

/// 接收端的分片集合，负责「缺片 → 恢复」。
#[derive(Debug, Clone)]
pub struct FecFrameSet {
    /// 参数。
    profile: FecProfile,
    /// 已观测到的单片长度；恢复阶段所有分片都按这个长度补齐。
    shard_size: usize,
    /// 按下标存放的分片，长度恒为 `k + m`。
    shards: Vec<Option<Vec<u8>>>,
}

impl FecFrameSet {
    /// 按参数新建一个空集合。
    pub fn new(profile: FecProfile) -> Self {
        Self { profile, shard_size: 0, shards: vec![None; profile.total_shards()] }
    }

    /// 从重组层交出来的分片集合构造。
    ///
    /// 校验长度：传入的分片数必须等于 `k + m`，单片长度不得超过已记录值。
    pub fn from_shards(
        profile: FecProfile,
        shards: Vec<Option<Vec<u8>>>,
    ) -> Result<Self, FecError> {
        profile.validate()?;
        if shards.len() != profile.total_shards() {
            return Err(FecError::ShardCountMismatch {
                expected: profile.total_shards(),
                got: shards.len(),
            });
        }

        let mut set = Self { profile, shard_size: 0, shards };
        set.shard_size =
            set.shards.iter().filter_map(|slot| slot.as_ref().map(Vec::len)).max().unwrap_or(0);
        // 短的只可能是最后一个数据片（尾部补 0 不在线上），恢复阶段按 0 补齐即可；
        // 这里只拒绝超过最大片长的非法输入。
        for (index, slot) in set.shards.iter().enumerate() {
            if let Some(bytes) = slot
                && bytes.len() > set.shard_size
            {
                return Err(FecError::ShardTooLarge {
                    index,
                    len: bytes.len(),
                    shard_size: set.shard_size,
                });
            }
        }
        Ok(set)
    }

    /// 投入一片；重复投入返回 `false`。
    pub fn insert(&mut self, index: usize, bytes: Vec<u8>) -> Result<bool, FecError> {
        if index >= self.shards.len() {
            return Err(FecError::ShardCountMismatch {
                expected: self.shards.len(),
                got: index + 1,
            });
        }
        if bytes.len() > self.shard_size {
            self.shard_size = bytes.len();
        }
        if self.shards[index].is_some() {
            return Ok(false);
        }
        self.shards[index] = Some(bytes);
        Ok(true)
    }

    /// 已收到的分片数。
    pub fn received(&self) -> usize {
        self.shards.iter().filter(|slot| slot.is_some()).count()
    }

    /// 数据片是否已经全部到齐（此时解码零运算）。
    pub fn data_complete(&self) -> bool {
        self.shards[..self.profile.data_shards].iter().all(Option::is_some)
    }

    /// 解码出原始帧。
    ///
    /// 分两种路径：
    /// - 数据片全到 → 直接拼接并裁剪，不做任何 GF 运算（绝大多数帧走这里）；
    /// - 缺若干数据片 → 用同样数量的校验片建方程组求解。
    pub fn decode(&self) -> Result<Vec<u8>, FecError> {
        self.profile.validate()?;
        let data_shards = self.profile.data_shards;

        let missing_data: Vec<usize> =
            (0..data_shards).filter(|&index| self.shards[index].is_none()).collect();
        if missing_data.is_empty() {
            return self.assemble(&|index| self.shards[index].clone());
        }

        let available_parity: Vec<usize> = (0..self.profile.parity_shards)
            .filter(|&parity_index| self.shards[data_shards + parity_index].is_some())
            .collect();
        if available_parity.len() < missing_data.len() {
            return Err(FecError::NotEnoughShards {
                needed: missing_data.len(),
                received: available_parity.len(),
            });
        }

        // 只用「缺失数据片数量」那么多条校验方程，矩阵规模等于缺片数，
        // 而不是 k×k。IDR 丢 10 片时从 104×104 降到 10×10，代价从百毫秒级
        // 降到毫秒级。
        let used_rows = &available_parity[..missing_data.len()];
        let mut matrix = vec![0u8; missing_data.len() * missing_data.len()];
        for (row, &parity_index) in used_rows.iter().enumerate() {
            for (col, &data_index) in missing_data.iter().enumerate() {
                matrix[row * missing_data.len() + col] =
                    cauchy_coefficient(parity_index, data_index, self.profile.parity_shards);
            }
        }
        let inverse = matrix_inverse(&matrix, missing_data.len())?;

        // 每条方程先把已知数据片的贡献减掉（异或域里「减」就是「加」）。
        let mut right_hand_sides: Vec<Vec<u8>> = Vec::with_capacity(used_rows.len());
        for &parity_index in used_rows {
            let mut rhs = self.shards[data_shards + parity_index].clone().unwrap_or_default();
            rhs.resize(self.shard_size, 0);
            for data_index in 0..data_shards {
                if missing_data.contains(&data_index) {
                    continue;
                }
                let Some(shard) = self.shards[data_index].as_deref() else {
                    continue;
                };
                let coefficient =
                    cauchy_coefficient(parity_index, data_index, self.profile.parity_shards);
                if coefficient == 0 {
                    continue;
                }
                if coefficient == 1 {
                    xor_into(&mut rhs, shard);
                } else {
                    xor_scaled_into(&mut rhs, shard, coefficient);
                }
            }
            right_hand_sides.push(rhs);
        }

        // 解出缺失数据片：每个缺失片是对各行 rhs 的线性组合。
        let mut recovered: Vec<(usize, Vec<u8>)> = Vec::with_capacity(missing_data.len());
        for (col, &data_index) in missing_data.iter().enumerate() {
            let mut shard = vec![0u8; self.shard_size];
            for (row, rhs) in right_hand_sides.iter().enumerate() {
                let coefficient = inverse[col * missing_data.len() + row];
                if coefficient == 0 {
                    continue;
                }
                if coefficient == 1 {
                    xor_into(&mut shard, rhs);
                } else {
                    xor_scaled_into(&mut shard, rhs, coefficient);
                }
            }
            recovered.push((data_index, shard));
        }

        let recovered_map = recovered;
        self.assemble(&|index| {
            if let Some(shard) = &self.shards[index] {
                return Some(shard.clone());
            }
            recovered_map
                .iter()
                .find(|(recovered_index, _)| *recovered_index == index)
                .map(|(_, bytes)| bytes.clone())
        })
    }

    /// 把数据片拼成原始帧，并按帧长前缀裁剪。
    fn assemble<F>(&self, lookup: &F) -> Result<Vec<u8>, FecError>
    where
        F: Fn(usize) -> Option<Vec<u8>>,
    {
        let data_shards = self.profile.data_shards;
        let mut payload = Vec::with_capacity(self.shard_size * data_shards);
        for index in 0..data_shards {
            let shard = lookup(index).ok_or(FecError::NotEnoughShards {
                needed: data_shards,
                received: self.received(),
            })?;
            if payload.len() < index * self.shard_size {
                // 前一片短了，说明分片长度不一致；补 0 保持对齐。
                payload.resize(index * self.shard_size, 0);
            }
            payload.extend_from_slice(&shard);
        }
        payload.resize(self.shard_size * data_shards, 0);

        let declared =
            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
        let capacity = payload.len().saturating_sub(FRAME_LENGTH_PREFIX_LEN);
        if declared > capacity {
            return Err(FecError::BadFrameLength { declared, capacity });
        }
        Ok(payload[FRAME_LENGTH_PREFIX_LEN..FRAME_LENGTH_PREFIX_LEN + declared].to_vec())
    }
}

/// 把 `src` 异或进 `dst`，长度按两者较短者。
#[inline]
fn xor_into(dst: &mut [u8], src: &[u8]) {
    let len = dst.len().min(src.len());
    for (d, s) in dst.iter_mut().zip(src.iter()).take(len) {
        *d ^= *s;
    }
}

/// 把 `src` 乘上常数 `coefficient` 后异或进 `dst`。
#[inline]
fn xor_scaled_into(dst: &mut [u8], src: &[u8], coefficient: u8) {
    let len = dst.len().min(src.len());
    for (d, s) in dst.iter_mut().zip(src.iter()).take(len) {
        *d ^= gf_mul(*s, coefficient);
    }
}

/// 求 `size × size` 矩阵在 GF(256) 上的逆。
///
/// 用「增广单位矩阵 + 高斯-约当消元」：把 `[M | I]` 化成 `[I | M^-1]`。
/// `size` 最大 31（I 帧加冗余时的最大缺片数），因此这里不需要做任何
/// 稀疏化或分块优化。
fn matrix_inverse(matrix: &[u8], size: usize) -> Result<Vec<u8>, FecError> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let stride = size * 2;
    let mut aug = vec![0u8; size * stride];

    for row in 0..size {
        aug[row * stride..row * stride + size]
            .copy_from_slice(&matrix[row * size..row * size + size]);
        aug[row * stride + size + row] = 1;
    }

    for col in 0..size {
        // 找主元；Cauchy 子矩阵保证必然存在非零主元。
        let pivot = (col..size)
            .find(|&row| aug[row * stride + col] != 0)
            .ok_or(FecError::MatrixSingular { size })?;
        if pivot != col {
            for offset in 0..stride {
                aug.swap(col * stride + offset, pivot * stride + offset);
            }
        }

        // 主元归一化。
        let pivot_value = aug[col * stride + col];
        let pivot_inverse = gf_inv(pivot_value);
        for offset in 0..stride {
            aug[col * stride + offset] = gf_mul(aug[col * stride + offset], pivot_inverse);
        }

        // 其余行消元。
        for row in 0..size {
            if row == col {
                continue;
            }
            let factor = aug[row * stride + col];
            if factor == 0 {
                continue;
            }
            for offset in 0..stride {
                let term = gf_mul(factor, aug[col * stride + offset]);
                aug[row * stride + offset] = gf_add(aug[row * stride + offset], term);
            }
        }
    }

    let mut inverse = vec![0u8; size * size];
    for row in 0..size {
        inverse[row * size..row * size + size]
            .copy_from_slice(&aug[row * stride + size..row * stride + stride]);
    }
    Ok(inverse)
}

/// 丢包率自适应：按指数滑动平均决定是否提高冗余。
///
/// 之所以要自适应：3% 丢包时 +18% 冗余刚好够用，但链路一旦抖到 8%，
/// 固定参数会让 P 帧断链率飙升。反过来，链路很好时多发的 9% 也是浪费。
#[derive(Debug, Clone, Copy)]
pub struct FecAdaptor {
    /// 丢包率指数平均值，千分比。
    loss_permille: u32,
}

impl FecAdaptor {
    /// 平滑权重：新样本占 1/8。
    ///
    /// 1/8 ≈ 8 帧窗口（30 fps 下约 0.27 s）：足够快跟上链路变化，
    /// 又不会被单帧突发骗到。
    pub const SMOOTHING_DIVISOR: u32 = 8;

    /// 判定「需要加冗余」的丢包率阈值，千分比（3%）。
    pub const AGGRESSIVE_THRESHOLD_PERMILLE: u32 = 30;

    /// 新建一个「链路干净」的自适应器。
    pub const fn new() -> Self {
        Self { loss_permille: 0 }
    }

    /// 用一次观测更新丢包率估计。
    ///
    /// `total` 为 0 时直接忽略，避免除零。
    pub fn observe(&mut self, lost: u32, total: u32) {
        if total == 0 {
            return;
        }
        let sample_permille = lost.saturating_mul(1000) / total;
        // 整数指数平均：new = old + (sample - old) / 8
        let delta = sample_permille as i64 - self.loss_permille as i64;
        let smoothed = self.loss_permille as i64 + delta / i64::from(Self::SMOOTHING_DIVISOR);
        self.loss_permille = smoothed.clamp(0, 1000) as u32;
    }

    /// 当前丢包率估计，千分比。
    pub fn loss_permille(&self) -> u32 {
        self.loss_permille
    }

    /// 是否需要提高冗余。
    pub fn is_aggressive(&self) -> bool {
        self.loss_permille >= Self::AGGRESSIVE_THRESHOLD_PERMILLE
    }

    /// 按帧类型选参数。
    ///
    /// 保留固定档位语义：测试与状态机里只关心「当前链路档位」的调用点
    /// 仍走这里，不因帧长变化而改变参数。
    pub fn profile(&self, is_idr: bool) -> FecProfile {
        FecProfile::select(is_idr, self.is_aggressive())
    }

    /// 按帧类型与帧长选参数：小帧走原档位，大帧动态扩片。
    ///
    /// 发送端必须用这个入口；接收端从 flags 的 parity 位还原 `m`，
    /// 不依赖本地档位，因此两端在丢包突变导致档位不一致时也能解码。
    pub fn profile_for_frame(&self, is_idr: bool, frame_len: usize) -> FecProfile {
        FecProfile::fit(is_idr, self.is_aggressive(), frame_len)
    }
}

impl Default for FecAdaptor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 小号参数，用于快速验证恢复逻辑（不必每次都跑 104 片）。
    fn small_profile() -> FecProfile {
        FecProfile { data_shards: 8, parity_shards: 3 }
    }

    /// 造一帧可预测的内容，长度随参数变化。
    fn frame_of(len: usize) -> Vec<u8> {
        (0..len).map(|index| (index * 31 + 7) as u8).collect()
    }

    #[test]
    fn gf_tables_are_consistent() {
        // 每个非零元素乘 1 等于自身；乘 0 等于 0。
        for value in 1u8..=255 {
            assert_eq!(gf_mul(value, 1), value);
            assert_eq!(gf_mul(value, 0), 0);
            assert_eq!(gf_mul(0, value), 0);
        }
        // a * a^-1 == 1
        for value in 1u8..=255 {
            assert_eq!(gf_mul(value, gf_inv(value)), 1);
        }
        // 分配律抽检：a*(b+c) == a*b + a*c
        for a in [1u8, 2, 7, 99, 255] {
            for b in [3u8, 44, 200] {
                for c in [5u8, 128, 251] {
                    assert_eq!(gf_mul(a, gf_add(b, c)), gf_add(gf_mul(a, b), gf_mul(a, c)));
                }
            }
        }
    }

    #[test]
    fn encoding_is_systematic() {
        let frame = frame_of(1000);
        let encoded = encode(small_profile(), &frame).unwrap();

        assert_eq!(encoded.datagram_count(), 11);
        assert_eq!(encoded.frame_len, 1000);
        // 前 k 片拼接后应包含原始明文（前面是 4 字节帧长前缀）。
        let mut data = Vec::new();
        for shard in encoded.shards.iter().take(8) {
            data.extend_from_slice(shard);
        }
        assert_eq!(&data[4..4 + frame.len()], frame.as_slice());
    }

    #[test]
    fn round_trip_without_loss() {
        let profile = small_profile();
        for len in [1usize, 7, 64, 1000, 4096] {
            let frame = frame_of(len);
            let encoded = encode(profile, &frame).unwrap();
            let shards = encoded.shards.iter().cloned().map(Some).collect();
            let set = FecFrameSet::from_shards(profile, shards).unwrap();
            assert!(set.data_complete());
            assert_eq!(set.decode().unwrap(), frame);
        }
    }

    #[test]
    fn recovers_any_single_missing_shard() {
        let profile = small_profile();
        let frame = frame_of(777);
        let encoded = encode(profile, &frame).unwrap();

        for missing in 0..encoded.datagram_count() {
            let shards: Vec<Option<Vec<u8>>> = encoded
                .shards
                .iter()
                .enumerate()
                .map(|(index, shard)| (index != missing).then(|| shard.clone()))
                .collect();
            let set = FecFrameSet::from_shards(profile, shards).unwrap();
            assert_eq!(set.decode().unwrap(), frame, "failed to recover shard {missing}");
        }
    }

    #[test]
    fn matrix_inverse_is_true_inverse() {
        // 用与解码相同的 2×2 Cauchy 子矩阵验证求逆：
        // 若 M·M^-1 != I，多片恢复必然错位。
        let matrix = vec![
            cauchy_coefficient(0, 2, 3),
            cauchy_coefficient(0, 7, 3),
            cauchy_coefficient(2, 2, 3),
            cauchy_coefficient(2, 7, 3),
        ];
        let inverse = matrix_inverse(&matrix, 2).unwrap();
        for row in 0..2usize {
            for col in 0..2usize {
                let mut acc = 0u8;
                for k in 0..2usize {
                    acc ^= gf_mul(matrix[row * 2 + k], inverse[k * 2 + col]);
                }
                assert_eq!(acc, u8::from(row == col), "row {row} col {col}");
            }
        }
    }

    #[test]
    fn recovers_up_to_parity_shard_losses() {
        let profile = small_profile();
        let frame = frame_of(2000);
        let encoded = encode(profile, &frame).unwrap();

        // 丢掉数据片 2、数据片 7、校验片 9（共 3 片 = m）。
        let missing = [2usize, 7, 9];
        let shards: Vec<Option<Vec<u8>>> = encoded
            .shards
            .iter()
            .enumerate()
            .map(|(index, shard)| (!missing.contains(&index)).then(|| shard.clone()))
            .collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }

    #[test]
    fn recovers_using_tail_parity_rows() {
        // 回归用：丢掉校验片 0，逼解码只能用校验片 1、2。
        // 曾经 encode 的内层循环遍历了会增长的 shards，第 2、3 个校验片
        // 把已生成的校验片当成数据片混了进去，只有用到靠后的校验行才暴露。
        let profile = small_profile();
        let frame = frame_of(3000);
        let encoded = encode(profile, &frame).unwrap();

        let missing = [0usize, 5, 8];
        let shards: Vec<Option<Vec<u8>>> = encoded
            .shards
            .iter()
            .enumerate()
            .map(|(index, shard)| (!missing.contains(&index)).then(|| shard.clone()))
            .collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }

    #[test]
    fn fails_when_more_data_shards_lost_than_parity() {
        let profile = small_profile();
        let frame = frame_of(500);
        let encoded = encode(profile, &frame).unwrap();

        // 丢 4 个数据片，只剩 3 个校验片，数学上不可能恢复。
        let missing = [0usize, 1, 2, 3];
        let shards: Vec<Option<Vec<u8>>> = encoded
            .shards
            .iter()
            .enumerate()
            .map(|(index, shard)| (!missing.contains(&index)).then(|| shard.clone()))
            .collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();

        assert_eq!(set.decode().unwrap_err(), FecError::NotEnoughShards { needed: 4, received: 3 });
    }

    #[test]
    fn insert_reports_duplicates() {
        let mut set = FecFrameSet::new(small_profile());
        assert!(set.insert(0, vec![1, 2, 3]).unwrap());
        assert!(!set.insert(0, vec![1, 2, 3]).unwrap());
        assert_eq!(set.received(), 1);
    }

    #[test]
    fn insert_rejects_out_of_range_index() {
        let mut set = FecFrameSet::new(small_profile());
        let err = set.insert(11, vec![0]).unwrap_err();
        assert!(matches!(err, FecError::ShardCountMismatch { .. }));
    }

    #[test]
    fn from_shards_rejects_wrong_count() {
        let err = FecFrameSet::from_shards(small_profile(), vec![None; 5]).unwrap_err();
        assert_eq!(err, FecError::ShardCountMismatch { expected: 11, got: 5 });
    }

    #[test]
    fn from_shards_tracks_max_shard_size() {
        let profile = small_profile();
        let mut shards: Vec<Option<Vec<u8>>> = vec![None; profile.total_shards()];
        shards[0] = Some(vec![0u8; 10]);
        shards[1] = Some(vec![0u8; 40]);

        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.shard_size, 40);
        assert_eq!(set.received(), 2);
    }

    #[test]
    fn bad_frame_length_is_rejected() {
        let profile = FecProfile { data_shards: 2, parity_shards: 1 };
        // 手搓一个声称长度远超容量的数据片。
        let mut shard = vec![0u8; 8];
        shard[..4].copy_from_slice(&9999u32.to_be_bytes());
        let shards = vec![Some(shard.clone()), Some(vec![0u8; 8]), Some(vec![0u8; 8])];
        let set = FecFrameSet::from_shards(profile, shards).unwrap();

        assert!(matches!(set.decode().unwrap_err(), FecError::BadFrameLength { .. }));
    }

    #[test]
    fn profile_validation_rejects_illegal_shapes() {
        assert!(FecProfile { data_shards: 0, parity_shards: 2 }.validate().is_err());
        assert!(FecProfile { data_shards: 2, parity_shards: 0 }.validate().is_err());
        assert!(FecProfile { data_shards: 250, parity_shards: 6 }.validate().is_err());
        assert!(FecProfile { data_shards: 250, parity_shards: 5 }.validate().is_ok());
    }

    #[test]
    fn frame_too_large_is_rejected() {
        let profile = FecProfile { data_shards: 2, parity_shards: 1 };
        let frame = frame_of(SCREEN_UDP_MAX_PAYLOAD * 2);
        let err = encode(profile, &frame).unwrap_err();
        assert!(matches!(err, FecError::FrameTooLarge { .. }));
    }

    #[test]
    fn document_profiles_have_expected_overhead() {
        assert_eq!(FecProfile::p_frame().total_shards(), 13);
        assert_eq!(FecProfile::p_frame().overhead_permille(), 181);
        assert_eq!(FecProfile::i_frame().total_shards(), 125);
        assert_eq!(FecProfile::i_frame().overhead_permille(), 201);
        assert!(
            FecProfile::p_frame_aggressive().overhead_permille()
                > FecProfile::p_frame().overhead_permille()
        );
        assert!(
            FecProfile::i_frame_aggressive().overhead_permille()
                > FecProfile::i_frame().overhead_permille()
        );
    }

    #[test]
    fn idr_sized_frame_fits_datagram_budget() {
        // §4.3：124,328 字节的 IDR 应切成 104 片数据片，单片不超过 1200 字节。
        let frame = frame_of(124_328);
        let encoded = encode(FecProfile::i_frame(), &frame).unwrap();

        assert!(encoded.shard_size <= SCREEN_UDP_MAX_PAYLOAD);
        assert_eq!(encoded.shards.len(), 125);
        for shard in &encoded.shards {
            assert_eq!(shard.len(), encoded.shard_size);
        }
    }

    #[test]
    fn empty_frame_round_trips() {
        let profile = small_profile();
        let frame: Vec<u8> = Vec::new();
        let encoded = encode(profile, &frame).unwrap();
        let shards = encoded.shards.iter().cloned().map(Some).collect();

        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }

    #[test]
    fn short_last_shard_still_recovers() {
        // 长度故意不整除，制造一个短末片；丢掉它以外的片仍要能恢复。
        let profile = small_profile();
        let frame = frame_of(5003);
        let encoded = encode(profile, &frame).unwrap();
        assert!(encoded.shards[7].len() == encoded.shard_size);

        let shards: Vec<Option<Vec<u8>>> = encoded
            .shards
            .iter()
            .enumerate()
            .map(|(index, shard)| (index != 7).then(|| shard.clone()))
            .collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }

    #[test]
    fn adaptor_starts_clean_and_reacts_to_loss() {
        let mut adaptor = FecAdaptor::new();
        assert_eq!(adaptor.loss_permille(), 0);
        assert!(!adaptor.is_aggressive());
        assert_eq!(adaptor.profile(false), FecProfile::p_frame());

        // 连续多次 10% 丢包，估计值应当越过 3% 阈值。
        for _ in 0..12 {
            adaptor.observe(10, 100);
        }
        assert!(adaptor.is_aggressive());
        assert_eq!(adaptor.profile(false), FecProfile::p_frame_aggressive());
        assert_eq!(adaptor.profile(true), FecProfile::i_frame_aggressive());
    }

    #[test]
    fn adaptor_ignores_zero_total() {
        let mut adaptor = FecAdaptor::new();
        adaptor.observe(5, 0);
        assert_eq!(adaptor.loss_permille(), 0);
    }

    #[test]
    fn adaptor_recovers_after_clean_link() {
        let mut adaptor = FecAdaptor::new();
        for _ in 0..12 {
            adaptor.observe(20, 100);
        }
        assert!(adaptor.is_aggressive());

        for _ in 0..40 {
            adaptor.observe(0, 100);
        }
        assert!(!adaptor.is_aggressive());
    }

    #[test]
    fn p_frame_recovers_any_two_missing_shards() {
        // P 帧正式参数 RS(11,2)：13 片里丢任意 2 片都必须完整恢复。
        let profile = FecProfile::p_frame();
        let frame = frame_of(1024);
        let encoded = encode(profile, &frame).unwrap();
        let total = encoded.datagram_count();
        assert_eq!(total, profile.total_shards());

        for first in 0..total {
            for second in first + 1..total {
                let shards: Vec<Option<Vec<u8>>> = encoded
                    .shards
                    .iter()
                    .enumerate()
                    .map(|(index, shard)| {
                        (index != first && index != second).then(|| shard.clone())
                    })
                    .collect();
                let set = FecFrameSet::from_shards(profile, shards).unwrap();
                assert_eq!(set.decode().unwrap(), frame, "丢 {first}/{second} 无法恢复");
            }
        }
    }

    #[test]
    fn p_frame_reports_not_enough_when_three_data_shards_lost() {
        // 丢 3 个数据片、只剩 2 个校验片：必须走 NotEnoughShards 降级路径。
        let profile = FecProfile::p_frame();
        let frame = frame_of(1024);
        let encoded = encode(profile, &frame).unwrap();
        let missing = [0usize, 1, 2];
        let shards: Vec<Option<Vec<u8>>> = encoded
            .shards
            .iter()
            .enumerate()
            .map(|(index, shard)| (!missing.contains(&index)).then(|| shard.clone()))
            .collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap_err(), FecError::NotEnoughShards { needed: 3, received: 2 });
    }

    #[test]
    fn profile_boundary_accepts_255_total_and_rejects_256() {
        // GF(256) 去掉 0 后只有 255 个元素：总数 255 合法，256 必须拒绝。
        let p = FecProfile::p_frame();
        let max_total = usize::from(u8::MAX);
        let over_total = max_total + 1;
        assert!(
            FecProfile { data_shards: max_total - p.parity_shards, parity_shards: p.parity_shards }
                .validate()
                .is_ok()
        );
        assert!(
            FecProfile {
                data_shards: over_total - p.parity_shards,
                parity_shards: p.parity_shards
            }
            .validate()
            .is_err()
        );
        // 校验片为 0、总数超限同样拒绝。
        assert!(FecProfile { data_shards: p.data_shards, parity_shards: 0 }.validate().is_err());
        assert!(
            FecProfile { data_shards: p.data_shards, parity_shards: over_total - p.data_shards }
                .validate()
                .is_err()
        );
    }

    #[test]
    fn fit_compacts_small_frames_and_keeps_legacy_at_full_boundary() {
        // 2048 B 的 P 帧只需 2 片数据片 + 2 片校验片（RS(2,2) 共 4 包，省去 9 个空包）。
        assert_eq!(
            FecProfile::fit(false, false, 2048),
            FecProfile { data_shards: 2, parity_shards: 2 }
        );
        // 加冗余档位保持 3 片校验片。
        assert_eq!(
            FecProfile::fit(false, true, 2048),
            FecProfile { data_shards: 2, parity_shards: 3 }
        );
        // 15 KiB 小 IDR 紧凑分片为 RS(13,3)，不再空拆 125 包。
        assert_eq!(
            FecProfile::fit(true, false, 15_000),
            FecProfile { data_shards: 13, parity_shards: 3 }
        );
        // 落满 11 个数据片（12,500 B）与 104 个数据片（124,328 B）时对齐原档位。
        assert_eq!(FecProfile::fit(false, false, 12_500), FecProfile::p_frame());
        assert_eq!(FecProfile::fit(true, false, 124_328), FecProfile::i_frame());

        // 紧凑分片编解码闭环验证：丢 2 片仍能完整恢复。
        let frame = frame_of(2048);
        let profile = FecProfile::fit(false, false, frame.len());
        let encoded = encode(profile, &frame).unwrap();
        assert_eq!(encoded.shards.len(), 4);
        let shards =
            vec![None, None, Some(encoded.shards[2].clone()), Some(encoded.shards[3].clone())];
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }

    #[test]
    fn fit_expands_data_shards_for_large_idr() {
        // Specter 1080p 关键帧实测约 168,488 B：旧档位会切成 1621 B/片被
        // encode 整帧拒绝。动态扩片后 k=141、m=ceil(141×20.1%)=29。
        let profile = FecProfile::fit(true, false, 168_488);
        assert_eq!(profile.data_shards, 141);
        assert_eq!(profile.parity_shards, 29);
        assert_eq!(profile.total_shards(), 170);
        assert!(profile.validate().is_ok());
    }

    #[test]
    fn fit_encodes_dynamic_profile_within_payload_limit() {
        // 扩片后的参数必须真的能编码，且每片不超过 UDP 载荷上限；
        // 接收端按同一组参数应能完整还原原始帧。
        let frame = frame_of(168_488);
        let profile = FecProfile::fit(true, false, frame.len());
        let encoded = encode(profile, &frame).unwrap();

        assert_eq!(encoded.shards.len(), 170);
        assert!(encoded.shard_size <= SCREEN_UDP_MAX_PAYLOAD);
        for shard in &encoded.shards {
            assert_eq!(shard.len(), encoded.shard_size);
        }

        let shards: Vec<Option<Vec<u8>>> = encoded.shards.iter().cloned().map(Some).collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }

    #[test]
    fn fit_respects_gf_total_bound() {
        // 约 400 KB 的帧按 1200 B/片需要 334 片数据片，加上校验片会超过
        // GF(256) 的 255 片硬上限；超限时先把校验片降到下限 2，再缩数据片，
        // 避免冗余把数据容量挤掉。
        let profile = FecProfile::fit(true, false, 400_000);
        assert_eq!(profile.parity_shards, FEC_DYNAMIC_MIN_PARITY);
        assert_eq!(profile.data_shards, FEC_MAX_TOTAL_SHARDS - FEC_DYNAMIC_MIN_PARITY);
        assert_eq!(profile.total_shards(), FEC_MAX_TOTAL_SHARDS);
        assert!(profile.validate().is_ok());

        // 缩片后单片仍有 1582 B，物理上放不进 255 片 x 1200 B，encode 必须
        // 以 FrameTooLarge 明确失败，而不是发出一个对端无法解码的参数。
        let err = encode(profile, &frame_of(400_000)).unwrap_err();
        assert!(matches!(err, FecError::FrameTooLarge { .. }));
    }

    #[test]
    fn fit_makes_3440x1440_idr_fit_by_dropping_parity_first() {
        // 真机 3440x1440 关键帧 284,968 B：按 1200 B/片需要 238 片数据片。
        // 旧逻辑先把 m 顶到 31 再缩 k 到 224，单片 1273 B 被整帧拒绝；
        // 新逻辑只把 m 降到 17、k 保持 238，单片 1198 B 可以正常编码。
        let frame = frame_of(284_968);
        let profile = FecProfile::fit(true, false, frame.len());

        assert_eq!(profile.data_shards, 238);
        assert_eq!(profile.parity_shards, 17);
        assert_eq!(profile.total_shards(), FEC_MAX_TOTAL_SHARDS);
        assert!(profile.validate().is_ok());

        let encoded = encode(profile, &frame).unwrap();
        assert!(encoded.shard_size <= SCREEN_UDP_MAX_PAYLOAD);
        assert_eq!(encoded.shards.len(), profile.total_shards());

        let shards: Vec<Option<Vec<u8>>> = encoded.shards.iter().cloned().map(Some).collect();
        let set = FecFrameSet::from_shards(profile, shards).unwrap();
        assert_eq!(set.decode().unwrap(), frame);
    }
}
