//! BOF 分片回调的重组。
//!
//! 持续流命令（剪贴板、截图、输入）搬进 BOF 以后，一次结果可能超过单条
//! 回调能承受的长度。Specter 侧的 `SlEmitChunk` 把结果切成若干片发回，本模块
//! 按 `(agent_id, request_id, kind)` 归并：
//!
//! * 乱序到达按 `seq` 排好；
//! * 30 秒没凑齐就丢弃，避免表无限增长；
//! * 单请求累计超过 4 MiB 直接判失败，防恶意 agent 撑爆内存。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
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

/// 分片最长等待时间：超过即认为该请求已失败或 agent 掉线。
const BOF_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

/// 单个 `(agent, request, kind)` 允许累计的最大字节数。
///
/// 剪贴板这类文本结果 4 MiB 已经远超协议自身上限（256 KiB），留足余量即可。
const MAX_PENDING_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// 截图单独放宽到 64 MiB：一张 4K 虚拟屏的 24 位 BMP 约 25 MiB，
/// 双 4K 屏约 50 MiB。超过这个尺寸请改走屏幕流（2590），不要用一次性截图。
const MAX_PENDING_SCREENSHOT_BYTES: usize = 64 * 1024 * 1024;

/// 单个请求允许的最大分片数：`total` 由 agent 给出，不能直接拿来分配。
const MAX_CHUNKS_PER_REQUEST: u32 = 4096;

/// 按分片种类取累计字节上限。
///
/// 截图是整张位图，不能套用文本类的 4 MiB 上限，否则 1080p 以上的屏幕
/// 会稳定超限、永远凑不齐；其余种类维持原限制，防止 agent 撑爆内存。
fn max_pending_bytes(kind: u32) -> usize {
    match kind {
        SL_CHUNK_KIND_SCREENSHOT => MAX_PENDING_SCREENSHOT_BYTES,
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

/// 跨回调保存的分片重组表。克隆共享同一张表。
#[derive(Clone, Default)]
pub(super) struct BofChunkTracker {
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
    pub(super) fn discard_request(&self, agent_id: u32, request_id: u32) -> usize {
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
mod tests {
    use super::*;

    fn frame(kind: u32, seq: u32, total: u32, data: &[u8]) -> ChunkFrame {
        ChunkFrame { kind, seq, total, data: data.to_vec() }
    }

    #[test]
    fn out_of_order_chunks_are_assembled_by_seq() {
        let tracker = BofChunkTracker::new();
        let kind = SL_CHUNK_KIND_CLIPBOARD;
        assert!(tracker.push(1, 2, frame(kind, 2, 3, b"ef")).is_none());
        assert!(tracker.push(1, 2, frame(kind, 0, 3, b"ab")).is_none());
        let assembled = tracker.push(1, 2, frame(kind, 1, 3, b"cd"));
        assert_eq!(assembled.as_deref(), Some(&b"abcdef"[..]));
    }

    #[test]
    fn duplicate_seq_keeps_first_copy() {
        let tracker = BofChunkTracker::new();
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, b"aa")).is_none());
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, b"zz")).is_none());
        let assembled = tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 1, 2, b"bb"));
        assert_eq!(assembled.as_deref(), Some(&b"aabb"[..]));
    }

    #[test]
    fn pending_chunks_expire_after_timeout() {
        let tracker = BofChunkTracker::new();
        let start = Instant::now();
        assert!(
            tracker.push_at(start, 1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, b"aa")).is_none()
        );
        let late = start + BOF_CHUNK_TIMEOUT + Duration::from_secs(1);
        // 第一片已超时被清掉，第二片只能重新开一个未完成的请求。
        assert!(tracker.push_at(late, 1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 1, 2, b"bb")).is_none());
    }

    #[test]
    fn oversized_request_is_rejected() {
        let tracker = BofChunkTracker::new();
        let huge = vec![0u8; MAX_PENDING_CHUNK_BYTES];
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 3, &huge)).is_none());
        // 再加 1 字节就会超过上限，整个请求被丢弃。
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 1, 3, b"x")).is_none());
        // 旧的已清空，最后一片单独到达也凑不齐。
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 2, 3, b"y")).is_none());
    }

    #[test]
    fn screenshot_kind_uses_larger_byte_budget() {
        let tracker = BofChunkTracker::new();
        // 5 MiB：已超过文本类 4 MiB 上限，但远小于截图 64 MiB 上限；
        // 一张 1080p 24 位 BMP 约 6 MiB，必须能过。
        let big = vec![0xA5u8; MAX_PENDING_CHUNK_BYTES + 1024 * 1024];

        let assembled = tracker.push(1, 2, frame(SL_CHUNK_KIND_SCREENSHOT, 0, 1, &big));
        assert_eq!(assembled.as_deref(), Some(&big[..]));

        // 同一份字节按剪贴板种类送：超过 4 MiB，整个请求被丢，返回 None。
        assert!(tracker.push(3, 4, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, &big)).is_none());
    }

    #[test]
    fn total_mismatch_restarts_request() {
        let tracker = BofChunkTracker::new();
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, b"aa")).is_none());
        // 总数变化：旧分片作废，本片也不当完成处理。
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 1, 3, b"bb")).is_none());
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 2, 3, b"cc")).is_none());
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 3, b"aa")).is_some());
    }

    #[test]
    fn discard_request_reports_dropped_bytes() {
        let tracker = BofChunkTracker::new();
        assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, b"aaaa")).is_none());
        assert_eq!(tracker.discard_request(1, 2), 4);
        assert_eq!(tracker.discard_request(1, 2), 0);
    }

    #[test]
    fn parse_chunk_reads_little_endian_header() {
        let data = b"hello";
        let mut payload = Vec::new();
        payload.extend_from_slice(&SL_CALLBACK_CHUNK.to_le_bytes());
        payload.extend_from_slice(&SL_CHUNK_KIND_CLIPBOARD.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
        payload.extend_from_slice(data);

        let parsed = parse_chunk(&payload, 20).expect("分片应能解析");
        assert_eq!(parsed.kind, SL_CHUNK_KIND_CLIPBOARD);
        assert_eq!(parsed.seq, 1);
        assert_eq!(parsed.total, 2);
        assert_eq!(parsed.data, data);
    }

    #[test]
    fn parse_chunk_rejects_truncated_and_bad_length() {
        let err = parse_chunk(&[0x53, 0, 0, 0], 20).unwrap_err();
        assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));

        let mut payload = Vec::new();
        payload.extend_from_slice(&SL_CALLBACK_CHUNK.to_le_bytes());
        payload.extend_from_slice(&SL_CHUNK_KIND_CLIPBOARD.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&9u32.to_le_bytes()); // 声明 9 字节却没带数据
        assert!(parse_chunk(&payload, 20).is_err());
    }
}
