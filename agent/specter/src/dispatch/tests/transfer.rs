use std::collections::HashMap;

use super::assert_error_response;

use red_cell_common::demon::{DemonCommand, DemonPackage};

use super::super::filesystem::{handle_fs_download, handle_fs_upload, handle_memfile};
use super::super::transfer::handle_transfer;
use super::super::{DispatchResult, MemFile, MemFileStore, dispatch};
use super::{decode_error_text, le_utf16le_payload, parse_u64_le};
use crate::config::SpecterConfig;
use crate::download::{
    DOWNLOAD_MODE_OPEN, DOWNLOAD_REASON_REMOVED, DownloadState, DownloadTracker,
};
use crate::job::JobStore;
use crate::token::TokenVault;

// ── CommandTransfer tests ───────────────────────────────────────────────

/// Build a CommandTransfer payload: `[subcmd: u32 LE][args…]`
fn transfer_payload(subcmd: u32, args: &[u8]) -> Vec<u8> {
    let mut v = subcmd.to_le_bytes().to_vec();
    v.extend_from_slice(args);
    v
}

#[test]
fn transfer_list_empty_returns_subcmd_only() {
    let payload = transfer_payload(0, &[]); // List = 0
    let downloads = DownloadTracker::new();
    let result = handle_transfer(&payload, &mut { downloads });
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandTransfer));
    // Payload: just the subcommand echo (4 bytes).
    assert_eq!(resp.payload.len(), 4);
    let subcmd_echo = u32::from_le_bytes(resp.payload[0..4].try_into().expect("u32"));
    assert_eq!(subcmd_echo, 0); // List
}

#[test]
fn transfer_list_with_active_download() {
    let mut downloads = DownloadTracker::new();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_tl_{}", rand::random::<u32>()));
    std::fs::write(&path, b"data").expect("write");
    let file = std::fs::File::open(&path).expect("open");
    let file_id = downloads.add(file, 1, 4);

    let payload = transfer_payload(0, &[]);
    let result = handle_transfer(&payload, &mut downloads);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond");
    };
    // Payload: subcmd(4) + file_id(4) + read_size(4) + state(4) = 16 bytes
    assert_eq!(resp.payload.len(), 16);
    let listed_id = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(listed_id, file_id);
    let state = u32::from_le_bytes(resp.payload[12..16].try_into().expect("u32"));
    assert_eq!(state, 1); // Running
    let _ = std::fs::remove_file(path);
}

#[test]
fn transfer_stop_found() {
    let mut downloads = DownloadTracker::new();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_ts_{}", rand::random::<u32>()));
    std::fs::write(&path, b"data").expect("write");
    let file = std::fs::File::open(&path).expect("open");
    let file_id = downloads.add(file, 1, 4);

    let payload = transfer_payload(1, &file_id.to_le_bytes());
    let result = handle_transfer(&payload, &mut downloads);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond");
    };
    // [subcmd(4)][found(4)][file_id(4)]
    assert_eq!(resp.payload.len(), 12);
    let found = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(found, 1);
    assert_eq!(downloads.get(file_id).expect("entry").state, DownloadState::Stopped);
    let _ = std::fs::remove_file(path);
}

#[test]
fn transfer_stop_not_found() {
    let mut downloads = DownloadTracker::new();
    let payload = transfer_payload(1, &0xDEADu32.to_le_bytes());
    let result = handle_transfer(&payload, &mut downloads);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond");
    };
    let found = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(found, 0);
}

#[test]
fn transfer_resume_found() {
    let mut downloads = DownloadTracker::new();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_tr_{}", rand::random::<u32>()));
    std::fs::write(&path, b"data").expect("write");
    let file = std::fs::File::open(&path).expect("open");
    let file_id = downloads.add(file, 1, 4);
    downloads.get_mut(file_id).expect("entry").state = DownloadState::Stopped;

    let payload = transfer_payload(2, &file_id.to_le_bytes());
    let result = handle_transfer(&payload, &mut downloads);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond");
    };
    let found = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(found, 1);
    assert_eq!(downloads.get(file_id).expect("entry").state, DownloadState::Running);
    let _ = std::fs::remove_file(path);
}

#[test]
fn transfer_remove_found_returns_multi_respond() {
    let mut downloads = DownloadTracker::new();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_trm_{}", rand::random::<u32>()));
    std::fs::write(&path, b"data").expect("write");
    let file = std::fs::File::open(&path).expect("open");
    let file_id = downloads.add(file, 1, 4);

    let payload = transfer_payload(3, &file_id.to_le_bytes());
    let result = handle_transfer(&payload, &mut downloads);
    let DispatchResult::MultiRespond(resps) = result else {
        panic!("expected MultiRespond, got {result:?}");
    };
    assert_eq!(resps.len(), 2);
    // First: [subcmd][found=1][file_id]
    let found = u32::from_le_bytes(resps[0].payload[4..8].try_into().expect("u32"));
    assert_eq!(found, 1);
    // Second: [subcmd][file_id][reason=REMOVED(1)]
    let reason = u32::from_le_bytes(resps[1].payload[8..12].try_into().expect("u32"));
    assert_eq!(reason, DOWNLOAD_REASON_REMOVED);
    let _ = std::fs::remove_file(path);
}

#[test]
fn transfer_remove_not_found_returns_single() {
    let mut downloads = DownloadTracker::new();
    let payload = transfer_payload(3, &0xBEEFu32.to_le_bytes());
    let result = handle_transfer(&payload, &mut downloads);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond");
    };
    let found = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(found, 0);
}

#[test]
fn transfer_unknown_subcommand_returns_error() {
    let mut downloads = DownloadTracker::new();
    let payload = transfer_payload(255, &[]);
    let result = handle_transfer(&payload, &mut downloads);
    assert_error_response(result, "unknown subcommand 255");
}

#[test]
fn transfer_empty_payload_returns_error() {
    let mut downloads = DownloadTracker::new();
    let result = handle_transfer(&[], &mut downloads);
    assert_error_response(result, "failed to parse subcommand");
}

// ── FS Download tests ───────────────────────────────────────────────────

#[test]
fn fs_download_opens_file_and_returns_open_header() {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_fsd_{}", rand::random::<u32>()));
    std::fs::write(&path, b"hello world").expect("write");

    let path_str = path.display().to_string();
    let rest = le_utf16le_payload(&path_str);
    let mut downloads = DownloadTracker::new();
    let result = handle_fs_download(2, &rest, 42, &mut downloads);

    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };

    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandFs));

    // Parse the LE header: [subcmd(4)][mode(4)][file_id(4)][file_size(8)][path…]
    let payload = &resp.payload;
    let subcmd = u32::from_le_bytes(payload[0..4].try_into().expect("u32"));
    assert_eq!(subcmd, 2); // Download
    let mode = u32::from_le_bytes(payload[4..8].try_into().expect("u32"));
    assert_eq!(mode, DOWNLOAD_MODE_OPEN);
    let file_size = u64::from_le_bytes(payload[12..20].try_into().expect("u64"));
    assert_eq!(file_size, 11); // "hello world".len()

    // Download should be registered.
    assert_eq!(downloads.len(), 1);

    let _ = std::fs::remove_file(path);
}

#[test]
fn fs_download_nonexistent_file_returns_error_response() {
    let rest = le_utf16le_payload("/tmp/specter_nonexistent_file_test_12345");
    let mut downloads = DownloadTracker::new();
    let result = handle_fs_download(2, &rest, 1, &mut downloads);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected error response, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&resp.payload);
    assert!(text.contains("Download failed for"), "unexpected text: {text}");
    assert!(downloads.is_empty());
}

// ── FS Upload tests ─────────────────────────────────────────────────────

#[test]
fn fs_upload_writes_file_from_memfile() {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_fsu_{}", rand::random::<u32>()));
    let path_str = path.display().to_string();
    let content = b"uploaded data";
    let mem_file_id: u32 = 42;

    // Pre-stage the MemFile.
    let mut mem_files: MemFileStore = HashMap::new();
    mem_files.insert(mem_file_id, MemFile::from_memory(content.len(), content.to_vec()));

    // Build payload: [path: bytes LE (UTF-16LE)][mem_file_id: u32 LE]
    let mut rest = le_utf16le_payload(&path_str);
    rest.extend_from_slice(&mem_file_id.to_le_bytes());

    let result = handle_fs_upload(3, &rest, &mut mem_files);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };

    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandFs));

    // Verify file was written.
    let written = std::fs::read(&path).expect("read back");
    assert_eq!(written, content);

    // Parse LE response: [subcmd(4)][file_size(4)][path…]
    let file_size = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(file_size, content.len() as u32);

    // MemFile should be consumed.
    assert!(!mem_files.contains_key(&mem_file_id));

    let _ = std::fs::remove_file(path);
}

#[test]
fn fs_upload_missing_memfile_returns_error_response() {
    let mut mem_files: MemFileStore = HashMap::new();
    // Build payload: [path: bytes LE][mem_file_id: u32 LE]
    let mut rest = le_utf16le_payload("/tmp/specter_test_no_memfile");
    rest.extend_from_slice(&99u32.to_le_bytes()); // non-existent memfile ID
    let result = handle_fs_upload(3, &rest, &mut mem_files);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected error response, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&resp.payload);
    assert!(text.contains("not found"), "unexpected text: {text}");
}

#[test]
fn fs_upload_incomplete_memfile_returns_error_response() {
    let mut mem_files: MemFileStore = HashMap::new();
    mem_files.insert(7, MemFile::from_memory(100, vec![0u8; 50])); // only half staged
    let mut rest = le_utf16le_payload("/tmp/specter_test_incomplete");
    rest.extend_from_slice(&7u32.to_le_bytes());
    let result = handle_fs_upload(3, &rest, &mut mem_files);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected error response, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::BeaconOutput));
    let text = decode_error_text(&resp.payload);
    assert!(text.contains("incomplete"), "unexpected text: {text}");
}

// ── MemFile tests ────────────────────────────────────────────────────────

/// Build a MemFile payload: [mem_file_id: u32 LE][total_size: u64 LE][chunk: bytes LE]
fn memfile_payload(mem_file_id: u32, total_size: u64, chunk: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&mem_file_id.to_le_bytes());
    v.extend_from_slice(&total_size.to_le_bytes());
    v.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    v.extend_from_slice(chunk);
    v
}

#[test]
fn parse_u64_le_reads_correct_value() {
    let buf = 0x0102_0304_0506_0708u64.to_le_bytes();
    let mut offset = 0;
    assert_eq!(parse_u64_le(&buf, &mut offset).expect("parse"), 0x0102_0304_0506_0708);
    assert_eq!(offset, 8);
}

#[test]
fn parse_u64_le_too_short_returns_error() {
    let buf = [0u8; 7];
    let mut offset = 0;
    assert!(parse_u64_le(&buf, &mut offset).is_err());
}

#[test]
fn memfile_single_chunk_complete() {
    let data = b"hello world";
    let payload = memfile_payload(1, data.len() as u64, data);
    let mut store: MemFileStore = HashMap::new();

    let result = handle_memfile(&payload, 10, &mut store);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandMemFile));
    assert_eq!(resp.request_id, 10);
    // success = true (1)
    assert_eq!(u32::from_le_bytes(resp.payload[4..8].try_into().unwrap()), 1);

    let entry = store.remove(&1).expect("memfile should exist");
    assert!(entry.is_complete());
    assert_eq!(entry.into_data().expect("read back"), data);
}

#[test]
fn memfile_multi_chunk_accumulates() {
    let mut store: MemFileStore = HashMap::new();
    let total: u64 = 10;

    // First chunk: 6 bytes.
    let payload1 = memfile_payload(5, total, &[1, 2, 3, 4, 5, 6]);
    let result1 = handle_memfile(&payload1, 1, &mut store);
    assert!(matches!(result1, DispatchResult::Respond(_)));
    assert!(!store.get(&5).expect("entry 5 exists").is_complete());

    // Second chunk: 4 bytes — completes the file.
    let payload2 = memfile_payload(5, total, &[7, 8, 9, 10]);
    let result2 = handle_memfile(&payload2, 2, &mut store);
    assert!(matches!(result2, DispatchResult::Respond(_)));
    assert!(store.get(&5).expect("entry 5 exists").is_complete());
    assert_eq!(
        store.remove(&5).expect("entry 5 removed").into_data().expect("read back"),
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
    );
}

#[test]
fn memfile_size_mismatch_returns_failure() {
    let mut store: MemFileStore = HashMap::new();

    // First chunk declares total_size = 10.
    let payload1 = memfile_payload(3, 10, &[1, 2, 3]);
    let _ = handle_memfile(&payload1, 1, &mut store);

    // Second chunk declares total_size = 20 (mismatch).
    let payload2 = memfile_payload(3, 20, &[4, 5, 6]);
    let result = handle_memfile(&payload2, 2, &mut store);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    // success = false (0)
    assert_eq!(u32::from_le_bytes(resp.payload[4..8].try_into().unwrap()), 0);
}

#[test]
fn memfile_truncates_overflow() {
    let mut store: MemFileStore = HashMap::new();
    // Declare total_size = 4 but send 6 bytes.
    let payload = memfile_payload(8, 4, &[1, 2, 3, 4, 5, 6]);
    let _ = handle_memfile(&payload, 1, &mut store);
    let entry = store.remove(&8).expect("entry 8 removed");
    assert!(entry.is_complete());
    assert_eq!(entry.into_data().expect("read back"), &[1, 2, 3, 4]);
}

#[test]
fn memfile_then_upload_end_to_end() {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("specter_test_mfu_{}", rand::random::<u32>()));
    let path_str = path.display().to_string();
    let content = b"memfile-upload";
    let mem_id: u32 = 77;

    let mut store: MemFileStore = HashMap::new();

    // Stage the MemFile.
    let mf_payload = memfile_payload(mem_id, content.len() as u64, content);
    let _ = handle_memfile(&mf_payload, 1, &mut store);
    assert!(store.get(&mem_id).expect("entry exists").is_complete());

    // Now issue the Upload command referencing the MemFile.
    let mut rest = le_utf16le_payload(&path_str);
    rest.extend_from_slice(&mem_id.to_le_bytes());
    let result = handle_fs_upload(3, &rest, &mut store);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandFs));

    // File written correctly.
    let written = std::fs::read(&path).expect("read back");
    assert_eq!(written, content);

    // MemFile consumed.
    assert!(!store.contains_key(&mem_id));

    let _ = std::fs::remove_file(path);
}

#[test]
fn dispatch_routes_command_memfile() {
    let mut config = SpecterConfig::default();
    let mut vault = TokenVault::new();
    let mut downloads = DownloadTracker::new();
    let mut mem_files: MemFileStore = HashMap::new();

    let payload = memfile_payload(1, 5, &[1, 2, 3, 4, 5]);
    let package = DemonPackage::new(DemonCommand::CommandMemFile, 1, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut vault,
        &mut downloads,
        &mut mem_files,
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    assert!(matches!(result, DispatchResult::Respond(_)));
    assert!(mem_files.contains_key(&1));
}

// ── dispatch routing tests for new commands ─────────────────────────────

#[test]
fn dispatch_routes_command_transfer() {
    let mut config = SpecterConfig::default();
    let mut vault = TokenVault::new();
    let mut downloads = DownloadTracker::new();
    let payload = transfer_payload(0, &[]); // Transfer::List
    let package = DemonPackage::new(DemonCommand::CommandTransfer, 1, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut vault,
        &mut downloads,
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    assert!(matches!(result, DispatchResult::Respond(_)));
}

// ── handle_memfile edge cases ────────────────────────────────────────────

#[test]
fn memfile_zero_size_completes_immediately() {
    let mut config = SpecterConfig::default();
    let mut mem_files: MemFileStore = HashMap::new();

    // Send a memfile with expected_size=0 and empty data.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes()); // file_id = 1
    payload.extend_from_slice(&0u64.to_le_bytes()); // expected_size = 0 (u64)
    payload.extend_from_slice(&0u32.to_le_bytes()); // chunk_len = 0
    let package = DemonPackage::new(DemonCommand::CommandMemFile, 1, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut mem_files,
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    // Zero-size memfile should return an ack response and be stored.
    assert!(matches!(result, DispatchResult::Respond(_)));
    assert!(mem_files.contains_key(&1));
}

#[test]
fn memfile_oversized_total_size_is_rejected() {
    let mut config = SpecterConfig::default();
    let mut mem_files: MemFileStore = HashMap::new();

    // total_size just above the 16 GiB sanity ceiling → must be rejected.
    // 注意：超过 8 MiB 的文件现在会被接收并落磁盘暂存，不再是「拒绝」；
    // 只有超出天花板的异常声明才会被拒。
    let oversized: u64 = 16 * 1024 * 1024 * 1024 + 1;
    let mut payload = Vec::new();
    payload.extend_from_slice(&42u32.to_le_bytes()); // file_id = 42
    payload.extend_from_slice(&oversized.to_le_bytes()); // total_size > MAX
    payload.extend_from_slice(&0u32.to_le_bytes()); // chunk_len = 0 (irrelevant)
    let package = DemonPackage::new(DemonCommand::CommandMemFile, 1, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut mem_files,
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    // Oversized → failure ack, entry must NOT be inserted.
    assert!(matches!(result, DispatchResult::Respond(_)));
    assert!(!mem_files.contains_key(&42), "oversized memfile must not be stored");
}

#[test]
fn memfile_at_exact_size_limit_is_accepted() {
    let mut config = SpecterConfig::default();
    let mut mem_files: MemFileStore = HashMap::new();

    // total_size exactly at the streaming threshold (8 MiB) → must be accepted.
    let max: u64 = 8 * 1024 * 1024;
    let mut payload = Vec::new();
    payload.extend_from_slice(&7u32.to_le_bytes()); // file_id = 7
    payload.extend_from_slice(&max.to_le_bytes()); // total_size == MAX
    payload.extend_from_slice(&0u32.to_le_bytes()); // chunk_len = 0
    let package = DemonPackage::new(DemonCommand::CommandMemFile, 1, payload);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut mem_files,
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    assert!(matches!(result, DispatchResult::Respond(_)));
    assert!(mem_files.contains_key(&7), "memfile at streaming threshold must be accepted");
}

// ── Streaming upload (disk staging) tests ───────────────────────────────

/// 大文件上传应选择磁盘后端：条目存在、状态在盘上、内容一致。
#[test]
fn memfile_above_threshold_uses_disk_backing() {
    use crate::dispatch::MEMFILE_DISK_STAGING_THRESHOLD;

    let mut store: MemFileStore = HashMap::new();
    // 声明大小刚好超过流式阈值，但只发一小块——磁盘后端必须按需写盘。
    let total: u64 = MEMFILE_DISK_STAGING_THRESHOLD as u64 + 4096;
    let chunk = vec![0x5Au8; 1024];
    let payload = memfile_payload(11, total, &chunk);
    let result = handle_memfile(&payload, 1, &mut store);
    assert!(matches!(result, DispatchResult::Respond(_)));

    let entry = store.get(&11).expect("large memfile should be staged");
    assert!(entry.is_on_disk(), "above-threshold memfile must stage on disk");
    assert!(!entry.is_complete());
    assert_eq!(entry.len(), chunk.len());
}

/// 超过 8 MiB 的文件走 upload 全程后，目标文件内容必须逐字节一致，
/// 且暂存临时文件已被清掉。
#[test]
fn large_upload_streams_to_disk_and_round_trips() {
    use crate::dispatch::MEMFILE_DISK_STAGING_THRESHOLD;

    let dir = std::env::temp_dir();
    let dest = dir.join(format!("specter_test_big_{}", rand::random::<u32>()));
    let dest_str = dest.display().to_string();

    let mut store: MemFileStore = HashMap::new();
    let total: usize = MEMFILE_DISK_STAGING_THRESHOLD + 3 * 1024 * 1024;
    // 分 3 块发：8 MiB + 2 MiB + 1 MiB。
    let chunks: Vec<Vec<u8>> = vec![
        vec![0xA5u8; MEMFILE_DISK_STAGING_THRESHOLD],
        vec![0x5Au8; 2 * 1024 * 1024],
        vec![0x0Fu8; 1024 * 1024],
    ];
    for c in &chunks {
        let payload = memfile_payload(12, total as u64, c);
        let result = handle_memfile(&payload, 1, &mut store);
        assert!(matches!(result, DispatchResult::Respond(_)));
    }
    assert!(store.get(&12).expect("staged").is_complete());

    let mut rest = le_utf16le_payload(&dest_str);
    rest.extend_from_slice(&12u32.to_le_bytes());
    let result = handle_fs_upload(3, &rest, &mut store);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got {result:?}");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandFs));

    // 目标文件大小与内容校验。
    let written = std::fs::read(&dest).expect("read back large file");
    assert_eq!(written.len(), total);
    let mut expect = Vec::with_capacity(total);
    for c in &chunks {
        expect.extend_from_slice(c);
    }
    assert_eq!(written, expect, "streamed file content must match byte for byte");

    // 回包里的 file_size 与声明大小一致。
    let file_size = u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32"));
    assert_eq!(file_size as usize, total);

    // 条目被消费；finish_to_path 走 rename 后临时文件已不在原路径。
    assert!(!store.contains_key(&12));

    let _ = std::fs::remove_file(dest);
}

/// 小文件仍走内存后端：BOF/.NET/PsImport 的语义不能变。
#[test]
fn memfile_below_threshold_stays_in_memory() {
    let mut store: MemFileStore = HashMap::new();
    let data = vec![0x11u8; 4096];
    let payload = memfile_payload(13, data.len() as u64, &data);
    let result = handle_memfile(&payload, 1, &mut store);
    assert!(matches!(result, DispatchResult::Respond(_)));
    let entry = store.get(&13).expect("small memfile should be staged");
    assert!(!entry.is_on_disk(), "below-threshold memfile must stay in RAM");
    assert!(entry.is_complete());
}

/// 磁盘后端写入失败时应回 nack 并丢弃条目，不留半截暂存文件。
///
/// 用只读句柄替换已打开的暂存文件句柄来稳定触发 `write_all` 失败，不依赖
/// Windows 文件锁/共享删除语义，也不做全局临时目录快照，避免并发或残留
/// 文件导致的偶发失败；同时只断言该条目自己创建的临时文件路径。
#[test]
fn memfile_disk_append_failure_drops_entry() {
    use crate::dispatch::{MEMFILE_DISK_STAGING_THRESHOLD, MemFile, MemFileBacking};

    let total: usize = MEMFILE_DISK_STAGING_THRESHOLD + 1024;
    let mut mf = MemFile::new(total).expect("disk-backed memfile");
    assert!(mf.is_on_disk());

    let temp_path = match mf.backing.as_ref() {
        Some(MemFileBacking::Disk { temp_path: Some(path), .. }) => path.clone(),
        other => panic!("expected disk backing with temp path, got {other:?}"),
    };
    assert!(temp_path.is_file(), "disk-backed memfile must create its staging file");

    // 正常追加成功。
    assert!(mf.append(&[1u8; 16]).is_ok());
    assert_eq!(mf.len(), 16);
    assert!(!mf.is_complete());

    // 换成只读句柄后，后续 write_all 在任何平台都必然失败。
    let readonly = std::fs::OpenOptions::new()
        .read(true)
        .open(&temp_path)
        .expect("open staging file read-only");
    match mf.backing.as_mut() {
        Some(MemFileBacking::Disk { file, .. }) => *file = readonly,
        other => panic!("expected disk backing, got {other:?}"),
    }

    let mut store: MemFileStore = HashMap::new();
    store.insert(17, mf);
    let payload = memfile_payload(17, total as u64, &[2u8; 8]);
    let result = handle_memfile(&payload, 1, &mut store);
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond nack");
    };
    assert_eq!(resp.command_id, u32::from(DemonCommand::CommandMemFile));
    assert_eq!(u32::from_le_bytes(resp.payload[0..4].try_into().expect("u32")), 17);
    assert_eq!(
        u32::from_le_bytes(resp.payload[4..8].try_into().expect("u32")),
        0,
        "append failure must nack the chunk"
    );
    assert!(!store.contains_key(&17), "failed entry must be dropped from the store");
    assert!(!temp_path.exists(), "dropping a failed entry must remove its temp file");
}
