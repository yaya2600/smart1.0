//! BOF 分片回调的重组。
//!
//! 持续流命令（剪贴板、截图、输入）搬进 BOF 以后，一次结果可能超过单条
//! 回调能承受的长度。Specter 侧的 `SlEmitChunk` 把结果切成若干片发回，本模块
//! 按 `(agent_id, request_id, kind)` 归并：
//!
//! * 乱序到达按 `seq` 排好；
//! * 30 秒没凑齐就丢弃，避免表无限增长；
//! * 单请求累计超过该种类的字节上限（默认 4 MiB，截图/屏幕流 64 MiB、凭据采集 32 MiB）直接判失败，防恶意 agent 撑爆内存。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::warn;

use super::CommandDispatchError;

/// Specter 自定义 BOF 回调子类型：分片结果。
///
/// 0x00、0x0d、1..=4 已被 Havoc 上游占用（见 `assembly.rs` 的 `BOF_*` 常量），
/// 这里取 ASCII 'S'（0x53）作为本项目扩展。
pub(super) const SL_CALLBACK_CHUNK: u32 = 0x53;

/// 分片种类：2610 剪贴板。与命令号保持一致，2510 / 2600 以后照此追加。
pub(super) const SL_CHUNK_KIND_CLIPBOARD: u32 = 2610;

/// 分片种类：2510 截图。BOF 产物与 Specter 原生 2510 响应同格式
/// （`[success u32 LE][len u32 LE][BMP]`），重组后直接复用原生解码器。
pub(super) const SL_CHUNK_KIND_SCREENSHOT: u32 = 2510;

/// 分片种类：2530 文件传输。
///
/// 与命令号对齐。真实数据由 `SlTransportSend/Recv`（KCP）承载；只有 KCP 不可用
/// 时 agent 才走 BOF 分片降级，重组后的字节按原生 `CommandTransfer` 回调体解析。
pub(super) const SL_CHUNK_KIND_TRANSFER: u32 = 2530;

/// 分片种类：2560 memfile（内存文件）。
///
/// 与 2530 同理：大块数据最终走 KCP，分片只作降级；重组后交给原生
/// `handle_mem_file_callback`，与命令行回执同一条落库路径。
pub(super) const SL_CHUNK_KIND_MEMFILE: u32 = 2560;

/// 分片种类：2590 屏幕流。
///
/// 屏幕流的主通道是独立 UDP 端口 2601（`core/src/screen_udp.rs`，FEC + NACK）；
/// agent 拿不到 UDP 时才用 BOF 分片降级，重组后交给 `handle_screen_stream_callback`
/// 送进同一个全局 `FrameSink`。
pub(super) const SL_CHUNK_KIND_SCREEN_STREAM: u32 = 2590;

/// 分片种类：2600 模拟输入。
///
/// 输入成功静默、失败单条原因文本。分片形态属降级路径，重组后交给
/// `handle_screen_input_callback`，与原生 2600 回执同口径。
pub(super) const SL_CHUNK_KIND_INPUT: u32 = 2600;

/// 分片种类：2580 凭据采集（Harvest）。
///
/// Specter 的 `bofs/harvest/harvest.c` 把枚举与读文件搬进 BOF，结果按
/// `[count u32 LE][kind][path][data]...` 编码后切 32 KiB 分片回传；重组后的
/// 字节与原生 2580 回执完全一致，直接交给 `handle_harvest_callback` 落库。
pub(super) const SL_CHUNK_KIND_HARVEST: u32 = 2580;

/// 分片种类：12 进程列表（`CommandProcList`）。
///
/// 与命令号对齐。Specter 的 `bofs/proc/proc.c` 一次枚举全部进程，结果按
/// 原生 12 号回执格式编码后切 32 KiB 分片；重组后交给
/// `handle_process_list_callback` 落库，形态与原生完全一致。
pub(super) const SL_CHUNK_KIND_PROC: u32 = 12;

/// 分片种类：4112 进程子命令（`CommandProc` = 0x1010）。
///
/// Modules / Grep / Memory / Kill 四条子命令共用这个种类；`Create` 仍走原生命令
/// （要回两段输出，BOF 不适合）。重组后的字节直接交给
/// `handle_process_command_callback`，由它按首字段 `subcmd` 再分流。
pub(super) const SL_CHUNK_KIND_PROC_COMMAND: u32 = 4112;

/// 分片种类：15 文件系统（`CommandFs`）。
///
/// 与命令号对齐。`bofs/fs/fs.c` 承载 Pwd/Cd/Dir/Cat/Remove/Mkdir/Copy/Move
/// 八条只读或短回执子命令；Download/Upload 依赖 agent 侧传输会话，仍走原生。
pub(super) const SL_CHUNK_KIND_FS: u32 = 15;

/// 分片种类：22 DLL 注入（`CommandInjectDll`）。
///
/// 与命令号对齐。BOF 产物只有一个 `[status u32]`，尺寸极小；登记成独立种类
/// 是为了让 `handle_chunk_callback` 能复用原生状态解码器。
pub(super) const SL_CHUNK_KIND_INJECT_DLL: u32 = 22;

/// 分片种类：24 Shellcode 注入（`CommandInjectShellcode`）。产物同 22，只有状态码。
pub(super) const SL_CHUNK_KIND_INJECT_SHELLCODE: u32 = 24;

/// 分片种类：26 SpawnDll（`CommandSpawnDll`）。产物同 22，只有状态码。
pub(super) const SL_CHUNK_KIND_SPAWN_DLL: u32 = 26;

/// 分片最长等待时间：超过即认为该请求已失败或 agent 掉线。
const BOF_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

/// 单个 `(agent, request, kind)` 允许累计的最大字节数。
///
/// 剪贴板这类文本结果 4 MiB 已经远超协议自身上限（256 KiB），留足余量即可。
const MAX_PENDING_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// 截图单独放宽到 64 MiB：一张 4K 虚拟屏的 24 位 BMP 约 25 MiB，
/// 双 4K 屏约 50 MiB。超过这个尺寸请改走屏幕流（2590），不要用一次性截图。
const MAX_PENDING_SCREENSHOT_BYTES: usize = 64 * 1024 * 1024;

/// 凭据采集种类的累计上限。
///
/// 与 agent 侧 `HARVEST_MAX_BYTES` 对齐：BOF 最多攒 32 MiB 结果，超出部分
/// 自己就停止写入。core 端再留同样上限，防止恶意 agent 突破约定撑爆内存。
const MAX_PENDING_HARVEST_BYTES: usize = 32 * 1024 * 1024;

/// 进程列表 / 进程子命令 / 文件系统的累计上限。
///
/// 与 agent 侧 `PROC_MAX_BYTES`、`FS_MAX_BYTES` 对齐：两者都按 32 MiB 封顶，
/// core 端再留同样上限，防止恶意 agent 突破约定撑爆内存。
const MAX_PENDING_PROC_BYTES: usize = 32 * 1024 * 1024;

/// 屏幕流种类的累计上限（仅登记用）。
///
/// 数值与截图档位一致：I 帧压缩后仍可能到几十 MiB，万一有人误用分片通道
/// 也不该比截图更早被拒。正常路径下该种类不会产生分片（见 `screen_udp`）。
const MAX_PENDING_SCREEN_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// 单个请求允许的最大分片数：`total` 由 agent 给出，不能直接拿来分配。
const MAX_CHUNKS_PER_REQUEST: u32 = 4096;

/// 按分片种类取累计字节上限。
///
/// 截图是整张位图，不能套用文本类的 4 MiB 上限，否则 1080p 以上的屏幕
/// 会稳定超限、永远凑不齐；其余种类维持原限制，防止 agent 撑爆内存。
fn max_pending_bytes(kind: u32) -> usize {
    match kind {
        // 截图与屏幕流都是整帧位图，单独放宽到 64 MiB。
        SL_CHUNK_KIND_SCREENSHOT => MAX_PENDING_SCREENSHOT_BYTES,
        SL_CHUNK_KIND_SCREEN_STREAM => MAX_PENDING_SCREEN_STREAM_BYTES,
        // 文件传输 / memfile 的真实通道是 KCP；若出现分片形态，单次回调
        // 也不该超过 memfile 的 4 MiB 分块，沿用文本档位即可。
        SL_CHUNK_KIND_TRANSFER | SL_CHUNK_KIND_MEMFILE => MAX_PENDING_CHUNK_BYTES,
        // 凭据采集整包（多个密钥/数据库文件拼接）放到 32 MiB，与 agent 侧
        // 的采集上限一致；文本档位的 4 MiB 会直接截断正常结果。
        SL_CHUNK_KIND_HARVEST => MAX_PENDING_HARVEST_BYTES,
        // 进程枚举与文件系统都可能一次回传几十万个条目，统一放宽到 32 MiB；
        // 注入三件只有状态码，维持文本档位即可。
        SL_CHUNK_KIND_PROC | SL_CHUNK_KIND_PROC_COMMAND | SL_CHUNK_KIND_FS => {
            MAX_PENDING_PROC_BYTES
        }
        SL_CHUNK_KIND_INJECT_DLL | SL_CHUNK_KIND_INJECT_SHELLCODE | SL_CHUNK_KIND_SPAWN_DLL => {
            MAX_PENDING_CHUNK_BYTES
        }
        // 剪贴板、输入以及任何未登记种类维持文本档位。
        SL_CHUNK_KIND_CLIPBOARD | SL_CHUNK_KIND_INPUT => MAX_PENDING_CHUNK_BYTES,
        _ => MAX_PENDING_CHUNK_BYTES,
    }
}

/// 分片固定头长度：kind / seq / total / len 各 4 字节。
const CHUNK_HEADER_LEN: usize = 16;

/// 外层回调子类型本身的长度。
const CALLBACK_TYPE_LEN: usize = 4;

/// 一个已解析的分片帧（外层 `callback_type` 已校验并丢弃）。
#[derive(Debug)]
pub(super) struct ChunkFrame {
    /// 分片属于哪条命令（2610 剪贴板等）。
    pub kind: u32,
    /// 分片序号，从 0 开始。
    pub seq: u32,
    /// 本次结果的总片数。
    pub total: u32,
    /// 该片承载的字节。
    pub data: Vec<u8>,
}

/// 从分片回调里按小端读一个 u32，越界返回 `None`。
fn read_u32_le(payload: &[u8], offset: &mut usize) -> Option<u32> {
    let end = (*offset).checked_add(4)?;
    let raw = payload.get(*offset..end)?;
    *offset = end;
    Some(u32::from_le_bytes(raw.try_into().ok()?))
}

/// 解析一条分片回调。
///
/// 线格式固定小端：`[callback_type u32][kind u32][seq u32][total u32][len u32][bytes]`。
/// 这里显式按小端读，不依赖 `CallbackParser` 的 agent 端序开关——分片是我们
/// 自己定义的扩展，只有 Specter 会发。
pub(super) fn parse_chunk(
    payload: &[u8],
    command_id: u32,
) -> Result<ChunkFrame, CommandDispatchError> {
    let invalid =
        |message: String| CommandDispatchError::InvalidCallbackPayload { command_id, message };

    if payload.len() < CALLBACK_TYPE_LEN + CHUNK_HEADER_LEN {
        return Err(invalid(format!(
            "分片回调头不足：需要至少 {} 字节，实际 {} 字节",
            CALLBACK_TYPE_LEN + CHUNK_HEADER_LEN,
            payload.len()
        )));
    }

    let mut offset = 0usize;
    let callback_type = read_u32_le(payload, &mut offset)
        .ok_or_else(|| invalid("分片回调子类型截断".to_owned()))?;
    if callback_type != SL_CALLBACK_CHUNK {
        return Err(invalid(format!(
            "分片回调子类型应为 0x{SL_CALLBACK_CHUNK:02X}，实际 0x{callback_type:02X}"
        )));
    }

    let kind = read_u32_le(payload, &mut offset).ok_or_else(|| invalid("缺少 kind".to_owned()))?;
    let seq = read_u32_le(payload, &mut offset).ok_or_else(|| invalid("缺少 seq".to_owned()))?;
    let total =
        read_u32_le(payload, &mut offset).ok_or_else(|| invalid("缺少 total".to_owned()))?;
    let len = read_u32_le(payload, &mut offset).ok_or_else(|| invalid("缺少 len".to_owned()))?;

    if total == 0 {
        return Err(invalid("总分片数为 0".to_owned()));
    }
    if total > MAX_CHUNKS_PER_REQUEST {
        return Err(invalid(format!("总分片数 {total} 超过上限 {MAX_CHUNKS_PER_REQUEST}")));
    }
    if seq >= total {
        return Err(invalid(format!("分片序号 {seq} 不小于总数 {total}")));
    }

    let remaining = payload.len() - offset;
    if len as usize != remaining {
        return Err(invalid(format!("分片长度不匹配：声明 {len} 字节，实际 {remaining} 字节")));
    }

    Ok(ChunkFrame { kind, seq, total, data: payload[offset..].to_vec() })
}

/// 重组表的键：同一 agent、同一任务、同一命令的分片归到一起。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ChunkKey {
    agent_id: u32,
    request_id: u32,
    kind: u32,
}

/// 一个尚未凑齐的请求。
struct PendingChunks {
    /// agent 声明的总片数。
    total: u32,
    /// 已到达的分片，按 seq 排序。
    parts: BTreeMap<u32, Vec<u8>>,
    /// 已累计字节数，用于总量上限判断。
    bytes: usize,
    /// 最近一次收到分片的时间，用于超时清理。
    last_seen: Instant,
}

#[derive(Default)]
struct TrackerState {
    pending: HashMap<ChunkKey, PendingChunks>,
}

impl TrackerState {
    /// 清掉超过 [`BOF_CHUNK_TIMEOUT`] 还没凑齐的请求。
    fn sweep(&mut self, now: Instant) {
        self.pending.retain(|key, pending| {
            let fresh = now.saturating_duration_since(pending.last_seen) < BOF_CHUNK_TIMEOUT;
            if !fresh {
                warn!(
                    agent_id = key.agent_id,
                    request_id = key.request_id,
                    kind = key.kind,
                    bytes = pending.bytes,
                    "BOF 分片超时未凑齐，已丢弃"
                );
            }
            fresh
        });
    }
}

/// 进程内唯一的 BOF 分片重组表。
///
/// 注册闭包在 `dispatch` 子树里各自新建一张表后，`execute_agent_task` 拿不到；
/// 而入队复位必须命中回调侧正在用的那张表。单进程单用户模式下全局共用一份即可，
/// 重组键是 `(agent_id, request_id, kind)`，不会跨 agent 串片。
static GLOBAL_BOF_CHUNK_TRACKER: OnceLock<BofChunkTracker> = OnceLock::new();

/// 取进程内共享的分片重组表。
pub(crate) fn global_bof_chunk_tracker() -> &'static BofChunkTracker {
    GLOBAL_BOF_CHUNK_TRACKER.get_or_init(BofChunkTracker::new)
}

/// 跨回调保存的分片重组表。克隆共享同一张表。
#[derive(Clone, Default)]
pub(crate) struct BofChunkTracker {
    inner: Arc<Mutex<TrackerState>>,
}

impl BofChunkTracker {
    /// 新建一张空表。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 收下一个分片；凑齐时返回按 `seq` 拼好的完整字节。
    pub(super) fn push(
        &self,
        agent_id: u32,
        request_id: u32,
        frame: ChunkFrame,
    ) -> Option<Vec<u8>> {
        self.push_at(Instant::now(), agent_id, request_id, frame)
    }

    /// 带显式时钟的 `push`，测试用它模拟超时。
    fn push_at(
        &self,
        now: Instant,
        agent_id: u32,
        request_id: u32,
        frame: ChunkFrame,
    ) -> Option<Vec<u8>> {
        let key = ChunkKey { agent_id, request_id, kind: frame.kind };
        // 锁被 poison 也不能丢分片：内部只是 HashMap，继续用 into_inner 的数据。
        let mut state = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!(agent_id, request_id, "BOF 分片表锁被 poison，继续使用内部数据");
                poisoned.into_inner()
            }
        };
        state.sweep(now);

        let mut drop_entry = false;
        {
            let pending = state.pending.entry(key).or_insert_with(|| PendingChunks {
                total: frame.total,
                parts: BTreeMap::new(),
                bytes: 0,
                last_seen: now,
            });
            pending.last_seen = now;

            if pending.total != frame.total {
                // 同一任务重试时总数会变，旧分片已经没有意义。
                // 本片要留下：重试用的是新总数，丢掉它等于白白少一片，
                // 而 agent 通常从头按 0 开始发，触发变化的往往正是 seq 0。
                warn!(
                    agent_id,
                    request_id,
                    kind = frame.kind,
                    old_total = pending.total,
                    new_total = frame.total,
                    "BOF 分片总数变化，清空旧分片后重新开始"
                );
                pending.total = frame.total;
                pending.parts.clear();
                pending.bytes = 0;
            }

            if pending.parts.contains_key(&frame.seq) {
                // 重传的分片保留首份，避免重复拼接。
                warn!(agent_id, request_id, seq = frame.seq, "BOF 分片重复，保留首份");
            } else if pending.bytes.saturating_add(frame.data.len()) > max_pending_bytes(frame.kind)
            {
                warn!(
                    agent_id,
                    request_id,
                    kind = frame.kind,
                    bytes = pending.bytes,
                    incoming = frame.data.len(),
                    "BOF 分片累计超过上限，丢弃整个请求"
                );
                drop_entry = true;
            } else {
                pending.bytes += frame.data.len();
                pending.parts.insert(frame.seq, frame.data);
            }
        }

        if drop_entry {
            state.pending.remove(&key);
            return None;
        }

        let complete = state
            .pending
            .get(&key)
            .map(|pending| pending.parts.len() as u32 == pending.total)
            .unwrap_or(false);
        if !complete {
            return None;
        }

        let pending = state.pending.remove(&key)?;
        let mut output = Vec::with_capacity(pending.bytes);
        for (_, part) in pending.parts {
            output.extend_from_slice(&part);
        }
        Some(output)
    }

    /// 丢弃某个任务的全部残留分片，返回被丢弃的字节数。
    ///
    /// `BOF_RAN_OK` 到达时调用：正常结束不该还有半截分片，有就说明 agent
    /// 中途失败，残留必须清掉。
    pub(crate) fn discard_request(&self, agent_id: u32, request_id: u32) -> usize {
        let mut state = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let keys: Vec<ChunkKey> = state
            .pending
            .keys()
            .filter(|key| key.agent_id == agent_id && key.request_id == request_id)
            .copied()
            .collect();
        let mut dropped = 0usize;
        for key in keys {
            if let Some(pending) = state.pending.remove(&key) {
                dropped += pending.bytes;
            }
        }
        dropped
    }
}

#[cfg(test)]
mod chunk_tests;
