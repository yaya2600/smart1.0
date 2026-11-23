//! `bof_chunks` 的分片重组单测。
//!
//! 单独成文件是为了让主模块留在 300 行口径以内；本文件只在测试构建里编译，
//! 不进入发布产物。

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
    assert!(tracker.push_at(start, 1, 2, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, b"aa")).is_none());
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

#[test]
fn transfer_kind_uses_default_budget() {
    // 2530 文件传输的真实通道是 KCP，分片形态下仍按文本档位限制。
    let tracker = BofChunkTracker::new();
    let huge = vec![0u8; MAX_PENDING_CHUNK_BYTES];
    assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_TRANSFER, 0, 2, &huge)).is_none());
    assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_TRANSFER, 1, 2, b"x")).is_none());
    assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_TRANSFER, 0, 2, b"y")).is_none());
}

#[test]
fn memfile_kind_uses_default_budget() {
    // 2560 memfile 与 2530 同档：4 MiB 是单次回调的硬上限。
    let tracker = BofChunkTracker::new();
    let huge = vec![0u8; MAX_PENDING_CHUNK_BYTES];
    assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_MEMFILE, 0, 2, &huge)).is_none());
    assert!(tracker.push(1, 2, frame(SL_CHUNK_KIND_MEMFILE, 1, 2, b"x")).is_none());
}

#[test]
fn screen_stream_kind_uses_screenshot_budget() {
    // 2590 只是登记：拼装逻辑与截图共用 64 MiB 档位，保证不会误判为超限。
    let tracker = BofChunkTracker::new();
    let big = vec![0x5Au8; MAX_PENDING_CHUNK_BYTES + 1024];
    let assembled = tracker.push(1, 2, frame(SL_CHUNK_KIND_SCREEN_STREAM, 0, 1, &big));
    assert_eq!(assembled.as_deref(), Some(&big[..]));
}

#[test]
fn input_kind_assembles_single_chunk() {
    // 2600 输入成功时静默，但登记后必须能像其它种类一样拼装。
    let tracker = BofChunkTracker::new();
    let assembled = tracker.push(1, 2, frame(SL_CHUNK_KIND_INPUT, 0, 1, b"ok"));
    assert_eq!(assembled.as_deref(), Some(&b"ok"[..]));
}

#[test]
fn harvest_kind_uses_harvest_byte_budget() {
    // 5 MiB：已超过文本类 4 MiB 上限，但远小于凭据采集 32 MiB 上限；
    // Cookie 库加多个 SSH 私钥拼接后很容易超过 4 MiB，必须能过。
    let tracker = BofChunkTracker::new();
    let big = vec![0x3Cu8; MAX_PENDING_CHUNK_BYTES + 1024 * 1024];

    let assembled = tracker.push(1, 2, frame(SL_CHUNK_KIND_HARVEST, 0, 1, &big));
    assert_eq!(assembled.as_deref(), Some(&big[..]));

    // 同一份字节按剪贴板种类送：超过 4 MiB，整个请求被丢，返回 None。
    assert!(tracker.push(3, 4, frame(SL_CHUNK_KIND_CLIPBOARD, 0, 2, &big)).is_none());
}
#[test]
fn proc_kind_uses_proc_byte_budget() {
    // 5 MiB：超过文本类 4 MiB 上限，但远小于进程枚举 32 MiB 上限。
    // 万级进程的列表连同用户名很容易超过 4 MiB，必须能过。
    let tracker = BofChunkTracker::new();
    let big = vec![0x11u8; MAX_PENDING_CHUNK_BYTES + 1024 * 1024];

    let assembled = tracker.push(1, 2, frame(SL_CHUNK_KIND_PROC, 0, 1, &big));
    assert_eq!(assembled.as_deref(), Some(&big[..]));

    // 4112 子命令共用同一档位。
    let assembled = tracker.push(3, 4, frame(SL_CHUNK_KIND_PROC_COMMAND, 0, 1, &big));
    assert_eq!(assembled.as_deref(), Some(&big[..]));

    // 15 文件系统同档：目录列表与 32 MiB 的 Cat 截断上限对齐。
    let assembled = tracker.push(5, 6, frame(SL_CHUNK_KIND_FS, 0, 1, &big));
    assert_eq!(assembled.as_deref(), Some(&big[..]));
}

#[test]
fn inject_kinds_use_default_budget() {
    // 22 / 24 / 26 的产物只有一个状态码，文本档位足够；这里只验证登记正确、
    // 能正常拼装，不期待它接受超大负载。
    let tracker = BofChunkTracker::new();
    for kind in [SL_CHUNK_KIND_INJECT_DLL, SL_CHUNK_KIND_INJECT_SHELLCODE, SL_CHUNK_KIND_SPAWN_DLL]
    {
        let assembled = tracker.push(1, 2, frame(kind, 0, 1, b"\x00\x00\x00\x00"));
        assert_eq!(assembled.as_deref(), Some(&b"\x00\x00\x00\x00"[..]));

        let huge = vec![0u8; MAX_PENDING_CHUNK_BYTES];
        assert!(tracker.push(3, 4, frame(kind, 0, 2, &huge)).is_none());
        assert!(tracker.push(3, 4, frame(kind, 1, 2, b"x")).is_none());
    }
}

#[test]
fn registered_kinds_are_distinct() {
    // 防复制粘贴写重：十三个已登记种类必须两两不等。
    let kinds = [
        SL_CHUNK_KIND_SCREENSHOT,
        SL_CHUNK_KIND_TRANSFER,
        SL_CHUNK_KIND_MEMFILE,
        SL_CHUNK_KIND_SCREEN_STREAM,
        SL_CHUNK_KIND_INPUT,
        SL_CHUNK_KIND_CLIPBOARD,
        SL_CHUNK_KIND_HARVEST,
        SL_CHUNK_KIND_PROC,
        SL_CHUNK_KIND_PROC_COMMAND,
        SL_CHUNK_KIND_FS,
        SL_CHUNK_KIND_INJECT_DLL,
        SL_CHUNK_KIND_INJECT_SHELLCODE,
        SL_CHUNK_KIND_SPAWN_DLL,
    ];
    for i in 0..kinds.len() {
        for j in (i + 1)..kinds.len() {
            assert_ne!(kinds[i], kinds[j], "分片种类重复：下标 {i} 与 {j}");
        }
    }
}
