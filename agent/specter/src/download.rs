//! Download tracker for managing active file transfers.
//!
//! Mirrors the Demon agent's `DOWNLOAD_DATA` linked list: each entry tracks an
//! open file handle, cumulative bytes read, and a state flag that the
//! `CommandTransfer` management commands can inspect or mutate.

use std::fs::File;
use std::io::Read;

use red_cell_common::transport::kcp::{KCP_MSS_BYTES, KCP_SND_WND};
use tracing::{info, warn};

// ─── Constants ──────────────────────────────────────────────────────────────

/// Default download chunk size per loop tick (2 MiB, 4x larger than Demon's 512 KB).
///
/// 走 KCP 2515 时会自动切成 `MAX_KCP_WRITE_DATA`（~150 KB）子包并受发送队列背压控制；
/// 走 HTTP 回落时整批合并进单次 POST 发送，大幅降低大文件下载的往返次数。
pub const DOWNLOAD_CHUNK_SIZE: usize = 2 * 1024 * 1024;

/// Download mode constants matching the Demon wire protocol.
pub const DOWNLOAD_MODE_OPEN: u32 = 0;
pub const DOWNLOAD_MODE_WRITE: u32 = 1;
pub const DOWNLOAD_MODE_CLOSE: u32 = 2;

/// Download close reason constants.
pub const DOWNLOAD_REASON_FINISHED: u32 = 0;
pub const DOWNLOAD_REASON_REMOVED: u32 = 1;

/// WRITE / CLOSE 包共用的固定头长度：`[2 u32 subcmd][mode u32][file_id u32][len u32]`。
///
/// 每 512 KB 片再按 KCP 发送窗口切开时，每个子包都要重带这份头，否则 core
/// 无法独立解析后续子包。
const DOWNLOAD_WRITE_HEADER_LEN: usize = 16;

/// 单条 WRITE 子包可携带的最大文件数据量。
///
/// 上限来自 KCP 发送窗口：一条消息加 4 字节通道头后必须不超过
/// `KCP_SND_WND` 个 `KCP_MSS_BYTES` 段，否则 `bof_transport::send_on_session`
/// 会整条拒收。减去通道头和 WRITE 头就是可用数据量。
///
/// 当前值：`128 * 1175 - 4 - 16 = 150380` 字节，512 KB 正好切成 4 条。
const MAX_KCP_WRITE_DATA: usize =
    KCP_SND_WND as usize * KCP_MSS_BYTES - 4 - DOWNLOAD_WRITE_HEADER_LEN;

/// State of a tracked download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum DownloadState {
    Running = 1,
    Stopped = 2,
    Remove = 3,
}

impl From<DownloadState> for u32 {
    fn from(s: DownloadState) -> u32 {
        s as u32
    }
}

/// A single active download being streamed to the teamserver.
#[derive(Debug)]
pub struct DownloadEntry {
    /// Random file ID shared between agent and teamserver.
    pub file_id: u32,
    /// Open file handle for reading chunks.
    pub file: File,
    /// The `request_id` from the original download task, used for callback packets.
    pub request_id: u32,
    /// Bytes remaining to read.
    pub remaining: u64,
    /// Cumulative bytes already read and sent.
    pub read_size: u64,
    /// Current transfer state.
    pub state: DownloadState,
}

/// Packet produced by the download push routine, ready to be sent as a callback.
#[derive(Debug, Clone)]
pub struct DownloadPacket {
    /// Command ID for the callback envelope (always `COMMAND_FS`).
    pub command_id: u32,
    /// The request ID to echo back in the callback.
    pub request_id: u32,
    /// Serialised payload bytes.
    pub payload: Vec<u8>,
}

/// Tracks all active file downloads for the agent.
#[derive(Debug, Default)]
pub struct DownloadTracker {
    entries: Vec<DownloadEntry>,
    /// Reusable chunk buffer to avoid per-push allocation.
    chunk_buf: Vec<u8>,
}

impl DownloadTracker {
    /// Create a new empty tracker.
    pub fn new() -> Self {
        Self { entries: Vec::new(), chunk_buf: Vec::new() }
    }

    /// Register a new download. Returns the assigned random file ID.
    pub fn add(&mut self, file: File, request_id: u32, file_size: u64) -> u32 {
        let file_id = rand::random::<u32>();
        info!(file_id = format_args!("{file_id:08x}"), file_size, "download added");
        self.entries.push(DownloadEntry {
            file_id,
            file,
            request_id,
            remaining: file_size,
            read_size: 0,
            state: DownloadState::Running,
        });
        file_id
    }

    /// Look up a download by file ID.
    pub fn get(&self, file_id: u32) -> Option<&DownloadEntry> {
        self.entries.iter().find(|e| e.file_id == file_id)
    }

    /// Look up a mutable download by file ID.
    pub fn get_mut(&mut self, file_id: u32) -> Option<&mut DownloadEntry> {
        self.entries.iter_mut().find(|e| e.file_id == file_id)
    }

    /// Return an iterator over `(file_id, read_size, state)` for all active entries.
    pub fn list(&self) -> impl Iterator<Item = (u32, u64, DownloadState)> + '_ {
        self.entries.iter().map(|e| (e.file_id, e.read_size, e.state))
    }

    /// Return whether there are any active downloads.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Push one chunk per running download, returning packets to send.
    ///
    /// This mirrors the Demon's `DownloadPush()` function: for each running
    /// download, read up to `DOWNLOAD_CHUNK_SIZE` bytes, emit a WRITE packet,
    /// and when the file is exhausted emit a CLOSE packet and mark for removal.
    /// Entries marked `Remove` are cleaned up at the end.
    pub fn push_chunks(&mut self, fs_command_id: u32) -> Vec<DownloadPacket> {
        if self.entries.is_empty() {
            return Vec::new();
        }

        // Ensure the chunk buffer is allocated.
        if self.chunk_buf.len() < DOWNLOAD_CHUNK_SIZE {
            self.chunk_buf.resize(DOWNLOAD_CHUNK_SIZE, 0);
        }

        let mut packets = Vec::new();

        for entry in &mut self.entries {
            if entry.state != DownloadState::Running {
                continue;
            }

            // Read a chunk from the file.
            let bytes_read = match entry.file.read(&mut self.chunk_buf) {
                Ok(n) => n,
                Err(e) => {
                    warn!(
                        file_id = format_args!("{:08x}", entry.file_id),
                        error = %e,
                        "download read failed — marking for removal"
                    );
                    entry.state = DownloadState::Remove;
                    0
                }
            };

            if bytes_read > 0 {
                entry.remaining = entry.remaining.saturating_sub(bytes_read as u64);
                entry.read_size += bytes_read as u64;

                // 一条 HTTP 回调包的大小对 KCP 来说可能超过一个发送窗口：
                // 这里先按 KCP 上限切成多条 WRITE，每条都带完整 16 字节头，
                // 让 core 能独立解析。走 HTTP 时同样成立——core 侧按同一套
                // 头格式逐条解析，不依赖一次回调只装一条 WRITE。
                push_write_packets(
                    &mut packets,
                    fs_command_id,
                    entry.request_id,
                    entry.file_id,
                    &self.chunk_buf[..bytes_read],
                );
            }

            // If file exhausted, send CLOSE and mark for removal.
            if bytes_read == 0 || entry.remaining == 0 {
                let mut close_payload = Vec::with_capacity(DOWNLOAD_WRITE_HEADER_LEN + 4);
                close_payload.extend_from_slice(&2u32.to_le_bytes()); // FS subcmd: Download
                close_payload.extend_from_slice(&DOWNLOAD_MODE_CLOSE.to_le_bytes());
                close_payload.extend_from_slice(&entry.file_id.to_le_bytes());
                close_payload.extend_from_slice(&DOWNLOAD_REASON_FINISHED.to_le_bytes());

                packets.push(DownloadPacket {
                    command_id: fs_command_id,
                    request_id: entry.request_id,
                    payload: close_payload,
                });

                entry.state = DownloadState::Remove;
            }
        }

        // Purge entries marked for removal.
        self.entries.retain(|e| e.state != DownloadState::Remove);

        packets
    }

    /// Mark all downloads whose `request_id` matches as [`DownloadState::Remove`].
    ///
    /// Returns the number of entries that were marked.  The actual cleanup
    /// happens on the next [`push_chunks`] call.
    pub fn mark_removed_by_request_id(&mut self, request_id: u32) -> usize {
        let mut count = 0;
        for entry in &mut self.entries {
            if entry.request_id == request_id && entry.state != DownloadState::Remove {
                entry.state = DownloadState::Remove;
                count += 1;
            }
        }
        count
    }

    /// Number of active downloads.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 把一段文件数据按 [`MAX_KCP_WRITE_DATA`] 切成若干 WRITE 包。
///
/// 每个子包都以完整 16 字节头开头（subcmd / mode / file_id / 本子包长度），
/// 这样 core 可以逐条独立解析，不需要跨包拼接长度。
fn push_write_packets(
    packets: &mut Vec<DownloadPacket>,
    fs_command_id: u32,
    request_id: u32,
    file_id: u32,
    data: &[u8],
) {
    for chunk in data.chunks(MAX_KCP_WRITE_DATA) {
        let mut payload = Vec::with_capacity(DOWNLOAD_WRITE_HEADER_LEN + chunk.len());
        payload.extend_from_slice(&2u32.to_le_bytes()); // FS subcmd: Download
        payload.extend_from_slice(&DOWNLOAD_MODE_WRITE.to_le_bytes());
        payload.extend_from_slice(&file_id.to_le_bytes());
        // 长度前缀同为小端：[u32 LE length][data]
        payload.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        payload.extend_from_slice(chunk);
        packets.push(DownloadPacket { command_id: fs_command_id, request_id, payload });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file_with_content(content: &[u8]) -> (File, std::path::PathBuf) {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("specter_test_{}", rand::random::<u32>()));
        {
            let mut f = File::create(&path).expect("create temp file");
            f.write_all(content).expect("write temp file");
        }
        let f = File::open(&path).expect("open temp file");
        (f, path)
    }

    #[test]
    fn add_and_get() {
        let mut tracker = DownloadTracker::new();
        let (file, path) = temp_file_with_content(b"hello");
        let file_id = tracker.add(file, 42, 5);
        assert!(tracker.get(file_id).is_some());
        assert_eq!(tracker.get(file_id).map(|e| e.request_id), Some(42));
        assert_eq!(tracker.len(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn list_returns_all_entries() {
        let mut tracker = DownloadTracker::new();
        let (f1, p1) = temp_file_with_content(b"aaa");
        let (f2, p2) = temp_file_with_content(b"bbb");
        tracker.add(f1, 1, 3);
        tracker.add(f2, 2, 3);
        let items: Vec<_> = tracker.list().collect();
        assert_eq!(items.len(), 2);
        let _ = std::fs::remove_file(p1);
        let _ = std::fs::remove_file(p2);
    }

    #[test]
    fn push_chunks_sends_write_and_close_for_small_file() {
        let content = b"test data";
        let mut tracker = DownloadTracker::new();
        let (file, path) = temp_file_with_content(content);
        let file_id = tracker.add(file, 10, content.len() as u64);

        let fs_cmd_id = 15; // CommandFs
        let packets = tracker.push_chunks(fs_cmd_id);

        // Should get a WRITE packet followed by a CLOSE packet.
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0].command_id, fs_cmd_id);
        assert_eq!(packets[0].request_id, 10);
        assert_eq!(packets[1].command_id, fs_cmd_id);
        assert_eq!(packets[1].request_id, 10);

        // Verify WRITE packet contains file_id and chunk data.
        let write_payload = &packets[0].payload;
        let mode = u32::from_le_bytes(write_payload[4..8].try_into().expect("mode"));
        assert_eq!(mode, DOWNLOAD_MODE_WRITE);
        let fid = u32::from_le_bytes(write_payload[8..12].try_into().expect("fid"));
        assert_eq!(fid, file_id);

        // Verify CLOSE packet.
        let close_payload = &packets[1].payload;
        let close_mode = u32::from_le_bytes(close_payload[4..8].try_into().expect("mode"));
        assert_eq!(close_mode, DOWNLOAD_MODE_CLOSE);
        let close_reason = u32::from_le_bytes(close_payload[12..16].try_into().expect("reason"));
        assert_eq!(close_reason, DOWNLOAD_REASON_FINISHED);

        // Entry should have been purged.
        assert!(tracker.is_empty());

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn push_chunks_splits_large_file_into_kcp_sized_writes() {
        // 2 MiB 是单轮读取上限；按 MAX_KCP_WRITE_DATA 切分后应得到 ceil(2MiB / 150380) 条 WRITE
        // 加 1 条 CLOSE。
        let content: Vec<u8> = (0..DOWNLOAD_CHUNK_SIZE).map(|i| (i % 251) as u8).collect();
        let mut tracker = DownloadTracker::new();
        let (file, path) = temp_file_with_content(&content);
        let file_id = tracker.add(file, 77, content.len() as u64);

        let expected_writes = DOWNLOAD_CHUNK_SIZE.div_ceil(MAX_KCP_WRITE_DATA);
        let expected_last_len = DOWNLOAD_CHUNK_SIZE - (expected_writes - 1) * MAX_KCP_WRITE_DATA;

        let fs_cmd_id = 15;
        let packets = tracker.push_chunks(fs_cmd_id);
        assert_eq!(packets.len(), expected_writes + 1, "2 MiB 应切成完整 WRITE 子包 + 1 条 CLOSE");

        let mut reassembled = Vec::with_capacity(content.len());
        for packet in &packets[..expected_writes] {
            let payload = &packet.payload;
            assert!(payload.len() >= DOWNLOAD_WRITE_HEADER_LEN);
            let mode = u32::from_le_bytes(payload[4..8].try_into().expect("mode"));
            assert_eq!(mode, DOWNLOAD_MODE_WRITE);
            let fid = u32::from_le_bytes(payload[8..12].try_into().expect("fid"));
            assert_eq!(fid, file_id, "每个子包都要重带同一个 file_id");
            let len = u32::from_le_bytes(payload[12..16].try_into().expect("len")) as usize;
            assert_eq!(
                len,
                payload.len() - DOWNLOAD_WRITE_HEADER_LEN,
                "长度前缀必须等于实际数据长"
            );
            assert!(len <= MAX_KCP_WRITE_DATA, "子包数据不得超过 KCP 窗口上限");
            reassembled.extend_from_slice(&payload[DOWNLOAD_WRITE_HEADER_LEN..]);
        }
        assert_eq!(
            packets[expected_writes - 1].payload.len() - DOWNLOAD_WRITE_HEADER_LEN,
            expected_last_len
        );
        assert_eq!(reassembled, content, "切包后必须能无损拼回原文件");

        // 最后一条是 CLOSE，reason 为 FINISHED。
        let close_payload = &packets[expected_writes].payload;
        let close_mode = u32::from_le_bytes(close_payload[4..8].try_into().expect("mode"));
        assert_eq!(close_mode, DOWNLOAD_MODE_CLOSE);

        assert!(tracker.is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn push_chunks_skips_stopped_downloads() {
        let mut tracker = DownloadTracker::new();
        let (file, path) = temp_file_with_content(b"data");
        let file_id = tracker.add(file, 1, 4);
        tracker.get_mut(file_id).expect("entry").state = DownloadState::Stopped;

        let packets = tracker.push_chunks(15);
        assert!(packets.is_empty());
        // Entry should still be present (not purged).
        assert_eq!(tracker.len(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn state_mutations() {
        let mut tracker = DownloadTracker::new();
        let (file, path) = temp_file_with_content(b"x");
        let file_id = tracker.add(file, 1, 1);

        // Stop
        tracker.get_mut(file_id).expect("entry").state = DownloadState::Stopped;
        assert_eq!(tracker.get(file_id).expect("entry").state, DownloadState::Stopped);

        // Resume
        tracker.get_mut(file_id).expect("entry").state = DownloadState::Running;
        assert_eq!(tracker.get(file_id).expect("entry").state, DownloadState::Running);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn empty_tracker_push_returns_nothing() {
        let mut tracker = DownloadTracker::new();
        let packets = tracker.push_chunks(15);
        assert!(packets.is_empty());
    }

    #[test]
    fn mark_removed_by_request_id_marks_matching_entries() {
        let mut tracker = DownloadTracker::new();
        let (f1, p1) = temp_file_with_content(b"aaa");
        let (f2, p2) = temp_file_with_content(b"bbb");
        let id1 = tracker.add(f1, 42, 3);
        let id2 = tracker.add(f2, 99, 3);

        let count = tracker.mark_removed_by_request_id(42);
        assert_eq!(count, 1);
        assert_eq!(tracker.get(id1).expect("entry").state, DownloadState::Remove);
        assert_eq!(tracker.get(id2).expect("entry").state, DownloadState::Running);

        let _ = std::fs::remove_file(p1);
        let _ = std::fs::remove_file(p2);
    }

    #[test]
    fn mark_removed_by_request_id_returns_zero_when_no_match() {
        let mut tracker = DownloadTracker::new();
        let (f1, p1) = temp_file_with_content(b"x");
        tracker.add(f1, 10, 1);

        let count = tracker.mark_removed_by_request_id(999);
        assert_eq!(count, 0);

        let _ = std::fs::remove_file(p1);
    }

    #[test]
    fn mark_removed_by_request_id_skips_already_removed() {
        let mut tracker = DownloadTracker::new();
        let (f1, p1) = temp_file_with_content(b"x");
        let id1 = tracker.add(f1, 42, 1);
        tracker.get_mut(id1).expect("entry").state = DownloadState::Remove;

        let count = tracker.mark_removed_by_request_id(42);
        assert_eq!(count, 0); // already removed, shouldn't count again

        let _ = std::fs::remove_file(p1);
    }
}
