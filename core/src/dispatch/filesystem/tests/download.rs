//! Download-specific tests for `handle_filesystem_callback`.
//!
//! Covers payload parsers (`parse_file_*`), the `DownloadTracker` state machine
//! via the Download subcommand, operator event shape, and loot persistence.

use red_cell_common::demon::{DemonCommand, DemonFilesystemCommand};
use red_cell_common::operator::OperatorMessage;
use tokio::time::{Duration, timeout};

use crate::AgentRegistry;
use crate::Database;
use crate::EventBus;
use crate::agents::Job;
use crate::dispatch::{DownloadState, DownloadTracker, LootContext};

use super::super::CommandDispatchError;
use super::super::download::{
    download_complete_event, download_progress_event, parse_file_chunk, parse_file_close,
    parse_file_open_header, persist_download, take_over_spool_file,
};
use super::super::handle_filesystem_callback;

use super::common::{add_u32_le, add_u64_le, add_utf16_le, dir_test_deps, stub_agent};

const CMD_ID: u32 = 0x1234;

/// 生成一个只含 `content` 的临时 spool 文件，模拟落盘后的下载产物。
async fn write_spool(content: &[u8]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "red-cell-test-spool-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("epoch")
            .as_nanos()
    ));
    tokio::fs::create_dir_all(&dir).await.expect("create dir");
    let path = dir.join("spool.part");
    tokio::fs::write(&path, content).await.expect("write spool");
    path
}

#[test]
fn parse_file_open_header_happy_path() {
    // file_id = 7 (BE), size = 1024 (BE), path = "C:\flag.txt"
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&7u32.to_be_bytes());
    bytes.extend_from_slice(&1024u32.to_be_bytes());
    bytes.extend_from_slice(b"C:\\flag.txt");

    let (file_id, size, path) = parse_file_open_header(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(file_id, 7);
    assert_eq!(size, 1024);
    assert_eq!(path, "C:\\flag.txt");
}

#[test]
fn parse_file_open_header_strips_null_terminator() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(b"path\0");

    let (_, _, path) = parse_file_open_header(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(path, "path");
}

#[test]
fn parse_file_open_header_empty_path() {
    // Exactly 8 bytes — no path bytes at all
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&42u32.to_be_bytes());
    bytes.extend_from_slice(&99u32.to_be_bytes());

    let (file_id, size, path) = parse_file_open_header(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(file_id, 42);
    assert_eq!(size, 99);
    assert_eq!(path, "");
}

#[test]
fn parse_file_open_header_too_short_returns_error() {
    let bytes = [0u8; 7];
    let err = parse_file_open_header(CMD_ID, &bytes).expect_err("expected Err");
    assert!(
        matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }),
        "expected InvalidCallbackPayload, got {err:?}"
    );
}

#[test]
fn parse_file_open_header_empty_slice_returns_error() {
    let err = parse_file_open_header(CMD_ID, &[]).expect_err("expected Err");
    assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));
}

// parse_file_chunk tests

#[test]
fn parse_file_chunk_happy_path() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&5u32.to_be_bytes());
    bytes.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

    let (file_id, chunk) = parse_file_chunk(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(file_id, 5);
    assert_eq!(chunk, &[0xDE, 0xAD, 0xBE, 0xEF]);
}

#[test]
fn parse_file_chunk_empty_chunk_data() {
    // Exactly 4 bytes — file_id only, empty chunk
    let bytes = 3u32.to_be_bytes();
    let (file_id, chunk) = parse_file_chunk(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(file_id, 3);
    assert!(chunk.is_empty());
}

#[test]
fn parse_file_chunk_too_short_returns_error() {
    let bytes = [0u8; 3];
    let err = parse_file_chunk(CMD_ID, &bytes).expect_err("expected Err");
    assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));
}

#[test]
fn parse_file_chunk_empty_slice_returns_error() {
    let err = parse_file_chunk(CMD_ID, &[]).expect_err("expected Err");
    assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));
}

// parse_file_close tests

#[test]
fn parse_file_close_happy_path() {
    let bytes = 0xDEAD_u32.to_be_bytes();
    let file_id = parse_file_close(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(file_id, 0xDEAD);
}

#[test]
fn parse_file_close_extra_bytes_ignored() {
    // More than 4 bytes is fine — only first 4 matter
    let mut bytes = 0x0000_0001u32.to_be_bytes().to_vec();
    bytes.extend_from_slice(&[0xFF, 0xFF]);
    let file_id = parse_file_close(CMD_ID, &bytes).expect("unwrap");
    assert_eq!(file_id, 1);
}

#[test]
fn parse_file_close_too_short_returns_error() {
    let bytes = [0u8; 3];
    let err = parse_file_close(CMD_ID, &bytes).expect_err("expected Err");
    assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));
}

#[test]
fn parse_file_close_empty_slice_returns_error() {
    let err = parse_file_close(CMD_ID, &[]).expect_err("expected Err");
    assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));
}

// DownloadTracker out-of-order state machine tests

fn sample_download_state() -> DownloadState {
    DownloadState {
        request_id: 1,
        task_id: String::new(),
        remote_path: "C:\\loot\\flag.txt".to_owned(),
        expected_size: 1024,
        received_bytes: 0,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-03-17T00:00:00Z".to_owned(),
    }
}

#[tokio::test]
async fn append_without_start_returns_error() {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0xAAAA_BBBB;
    let file_id = 42;

    let err = tracker.append(agent_id, file_id, b"chunk data").await.expect_err("expected Err");
    assert!(
        matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }),
        "expected InvalidCallbackPayload for append without start, got {err:?}"
    );
}

#[tokio::test]
async fn finish_without_start_returns_none() {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0xAAAA_BBBB;
    let file_id = 42;

    let result = tracker.finish(agent_id, file_id).await;
    assert!(result.is_none(), "finish without start should return None");
}

#[tokio::test]
async fn finish_after_start_returns_state() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0x1234_5678;
    let file_id = 7;
    let state = sample_download_state();

    tracker.start(agent_id, file_id, state.clone()).await.expect("start should succeed");
    let finished = tracker.finish(agent_id, file_id).await;
    // tracker.start 会用真实暂存文件替换传入的 spool_path，故逐字段断言。
    let finished = finished.expect("finish should return state");
    assert_eq!(finished.request_id, state.request_id);
    assert_eq!(finished.remote_path, state.remote_path);
    assert_eq!(finished.expected_size, state.expected_size);
    assert_eq!(finished.received_bytes, state.received_bytes);
    assert_eq!(finished.started_at, state.started_at);
    assert_eq!(tokio::fs::read(&finished.spool_path).await?, Vec::<u8>::new());
    Ok(())
}

#[tokio::test]
async fn double_finish_returns_none_on_second_call() {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0x1234_5678;
    let file_id = 7;

    tracker.start(agent_id, file_id, sample_download_state()).await.expect("start should succeed");
    let first = tracker.finish(agent_id, file_id).await;
    assert!(first.is_some());

    let second = tracker.finish(agent_id, file_id).await;
    assert!(second.is_none(), "second finish should return None after state was consumed");
}

#[tokio::test]
async fn append_after_finish_returns_error() {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0x1234_5678;
    let file_id = 7;

    tracker.start(agent_id, file_id, sample_download_state()).await.expect("start should succeed");
    let _ = tracker.finish(agent_id, file_id).await;

    let err = tracker.append(agent_id, file_id, b"late chunk").await.expect_err("expected Err");
    assert!(
        matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }),
        "append after finish should fail, got {err:?}"
    );
}

#[tokio::test]
async fn finish_wrong_agent_returns_none() {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0x1111_1111;
    let wrong_agent = 0x2222_2222;
    let file_id = 1;

    tracker.start(agent_id, file_id, sample_download_state()).await.expect("start should succeed");
    let result = tracker.finish(wrong_agent, file_id).await;
    assert!(result.is_none(), "finish with wrong agent_id should return None");
}

#[tokio::test]
async fn finish_wrong_file_id_returns_none() {
    let tracker = DownloadTracker::new(1024 * 1024);
    let agent_id = 0x1111_1111;
    let file_id = 1;
    let wrong_file_id = 99;

    tracker.start(agent_id, file_id, sample_download_state()).await.expect("start should succeed");
    let result = tracker.finish(agent_id, wrong_file_id).await;
    assert!(result.is_none(), "finish with wrong file_id should return None");
}

#[tokio::test]
async fn buffered_bytes_cleared_after_finish_without_start() {
    let tracker = DownloadTracker::new(1024 * 1024);
    // Calling finish on non-existent download should not affect buffered bytes.
    let _ = tracker.finish(0xDEAD, 0xBEEF).await;
    assert_eq!(tracker.buffered_bytes().await, 0);
}

// --- Download payload helpers (match CallbackParser LE encoding) ---

fn add_bytes_le(buf: &mut Vec<u8>, value: &[u8]) {
    add_u32_le(buf, u32::try_from(value.len()).expect("test data fits in u32"));
    buf.extend_from_slice(value);
}

pub(super) fn build_download_open_payload(
    file_id: u32,
    expected_size: u64,
    remote_path: &str,
) -> Vec<u8> {
    let mut buf = Vec::new();
    add_u32_le(&mut buf, u32::from(DemonFilesystemCommand::Download));
    add_u32_le(&mut buf, 0); // mode = open
    add_u32_le(&mut buf, file_id);
    add_u64_le(&mut buf, expected_size);
    add_utf16_le(&mut buf, remote_path);
    buf
}

pub(super) fn build_download_write_payload(file_id: u32, chunk: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    add_u32_le(&mut buf, u32::from(DemonFilesystemCommand::Download));
    add_u32_le(&mut buf, 1); // mode = write
    add_u32_le(&mut buf, file_id);
    add_bytes_le(&mut buf, chunk);
    buf
}

pub(super) fn build_download_close_payload(file_id: u32, reason: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    add_u32_le(&mut buf, u32::from(DemonFilesystemCommand::Download));
    add_u32_le(&mut buf, 2); // mode = close
    add_u32_le(&mut buf, file_id);
    add_u32_le(&mut buf, reason);
    buf
}

fn build_download_invalid_mode_payload(file_id: u32, mode: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    add_u32_le(&mut buf, u32::from(DemonFilesystemCommand::Download));
    add_u32_le(&mut buf, mode);
    add_u32_le(&mut buf, file_id);
    buf
}

// --- Download close-failure and invalid-mode tests ---

#[tokio::test]
async fn download_close_nonzero_reason_emits_removed_and_discards_loot() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    // 终态要写入 agent_responses，该表对 agents 有外键，先把 agent 建档。
    registry.insert(stub_agent(0xFA01)).await.expect("insert agent");
    let mut rx = events.subscribe();
    let agent_id = 0xFA01;
    let file_id = 0x77;
    let request_id = 0xBB;
    let remote_path = "C:\\Temp\\partial.bin";

    // Open the download.
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(file_id, 1024, remote_path),
    )
    .await
    .expect("open should succeed");

    // Drain the "Started" event.
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("should receive open event");

    // Append one chunk.
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_write_payload(file_id, b"partial-data"),
    )
    .await
    .expect("write should succeed");

    // Drain the "InProgress" event.
    let _ =
        timeout(Duration::from_millis(50), rx.recv()).await.expect("should receive progress event");

    // Close with non-zero reason (failure).
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_close_payload(file_id, 1),
    )
    .await
    .expect("close should succeed even with non-zero reason");

    // The close should emit a "Removed" progress event.
    let event = timeout(Duration::from_millis(50), rx.recv())
        .await
        .expect("should receive close event")
        .expect("should have broadcast event");

    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };
    assert_eq!(
        msg.info.extra.get("State").and_then(|v| v.as_str()),
        Some("Removed"),
        "failed download close should report State=Removed"
    );

    // No loot should have been persisted.
    let loot = db.loot().list_for_agent(agent_id).await.expect("loot query should work");
    assert!(loot.is_empty(), "failed download should not persist loot");

    // Tracker should be drained — no active downloads for this agent.
    let active = downloads.active_for_agent(agent_id).await;
    assert!(active.is_empty(), "tracker should be drained after failed close");

    // No further events expected.
    assert!(
        timeout(Duration::from_millis(50), rx.recv()).await.is_err(),
        "no extra events should be emitted after failed close"
    );
}

#[tokio::test]
async fn download_unsupported_mode_returns_invalid_callback_payload() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    let mut rx = events.subscribe();
    let agent_id = 0xFA02;
    let request_id = 0xCC;

    let err = handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_invalid_mode_payload(0x99, 42),
    )
    .await
    .expect_err("unsupported mode should return error");

    assert!(
        matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }),
        "expected InvalidCallbackPayload, got {err:?}"
    );

    // No events should have been emitted.
    assert!(
        timeout(Duration::from_millis(50), rx.recv()).await.is_err(),
        "no events should be emitted for unsupported download mode"
    );

    // No active downloads left behind.
    let active = downloads.active_for_agent(agent_id).await;
    assert!(active.is_empty(), "no partial state should remain after invalid mode");

    // No loot persisted.
    let loot = db.loot().list_for_agent(agent_id).await.expect("loot query should work");
    assert!(loot.is_empty(), "no loot should be stored for invalid mode");
}

// --- Happy-path download: open → chunk → close(reason=0) ---

#[tokio::test]
async fn download_happy_path_persists_loot_and_emits_all_events() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    registry.insert(stub_agent(0xFA03)).await.expect("insert agent");
    let mut rx = events.subscribe();
    let agent_id = 0xFA03;
    let file_id = 0x42;
    let request_id = 0xDD;
    let remote_path = "C:\\Users\\admin\\secret.docx";
    let chunk_data = b"hello-world-download-data";
    let expected_size = chunk_data.len() as u64;

    // 1) Open
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(file_id, expected_size, remote_path),
    )
    .await
    .expect("open should succeed");

    let event = timeout(Duration::from_millis(50), rx.recv())
        .await
        .expect("should receive Started event")
        .expect("broadcast");
    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };
    assert_eq!(msg.info.extra.get("State").and_then(|v| v.as_str()), Some("Started"),);
    assert_eq!(msg.info.extra.get("MiscType").and_then(|v| v.as_str()), Some("download-progress"),);
    assert_eq!(msg.info.extra.get("FileName").and_then(|v| v.as_str()), Some(remote_path),);
    assert_eq!(msg.info.extra.get("CurrentSize").and_then(|v| v.as_str()), Some("0"),);

    // 2) Write chunk
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_write_payload(file_id, chunk_data),
    )
    .await
    .expect("write should succeed");

    let event = timeout(Duration::from_millis(50), rx.recv())
        .await
        .expect("should receive InProgress event")
        .expect("broadcast");
    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };
    assert_eq!(msg.info.extra.get("State").and_then(|v| v.as_str()), Some("InProgress"),);
    let current_size_str = chunk_data.len().to_string();
    assert_eq!(
        msg.info.extra.get("CurrentSize").and_then(|v| v.as_str()),
        Some(current_size_str.as_str()),
    );

    // 3) Close with reason=0 (success)
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_close_payload(file_id, 0),
    )
    .await
    .expect("close should succeed");

    // Close emits two events: loot_new_event then download_complete_event
    let loot_event = timeout(Duration::from_millis(50), rx.recv())
        .await
        .expect("should receive loot-new event")
        .expect("broadcast");
    let OperatorMessage::AgentResponse(loot_msg) = &loot_event else {
        panic!("expected AgentResponse for loot, got {loot_event:?}");
    };
    assert_eq!(loot_msg.info.extra.get("MiscType").and_then(|v| v.as_str()), Some("loot-new"),);
    assert_eq!(loot_msg.info.extra.get("LootKind").and_then(|v| v.as_str()), Some("download"),);
    assert_eq!(loot_msg.info.extra.get("LootName").and_then(|v| v.as_str()), Some("secret.docx"),);

    let complete_event = timeout(Duration::from_millis(50), rx.recv())
        .await
        .expect("should receive download-complete event")
        .expect("broadcast");
    let OperatorMessage::AgentResponse(complete_msg) = &complete_event else {
        panic!("expected AgentResponse for completion, got {complete_event:?}");
    };
    assert_eq!(complete_msg.info.extra.get("MiscType").and_then(|v| v.as_str()), Some("download"),);
    // 完成事件只回放字节数，文件本体由 loot 落盘承载
    assert_eq!(
        complete_msg.info.extra.get("SizeBytes").and_then(|v| v.as_str()),
        Some(chunk_data.len().to_string().as_str()),
        "SizeBytes 应等于已传输字节数"
    );

    // Verify loot persisted in database
    let loot = db.loot().list_for_agent(agent_id).await.expect("loot query");
    assert_eq!(loot.len(), 1, "exactly one loot record should be persisted");
    let record = &loot[0];
    assert_eq!(record.kind, "download");
    assert_eq!(record.name, "secret.docx");
    assert_eq!(record.file_path.as_deref(), Some(remote_path));
    assert_eq!(record.size_bytes, Some(chunk_data.len() as i64));
    assert!(record.data.is_none(), "大文件不写 BLOB，改为落盘");
    let stored_path = record.storage_path.as_deref().expect("storage_path 应存在");
    assert_eq!(
        tokio::fs::read(stored_path).await.expect("读取落盘产物"),
        chunk_data,
        "落盘产物内容应与下载内容一致"
    );
    assert!(record.id.is_some(), "record should have a database ID");

    // Verify metadata fields
    let meta = record.metadata.as_ref().expect("metadata should be present");
    let file_id_hex = format!("{file_id:08X}");
    let request_id_hex = format!("{request_id:X}");
    let expected_size_str = expected_size.to_string();
    assert_eq!(meta.get("file_id").and_then(|v| v.as_str()), Some(file_id_hex.as_str()),);
    assert_eq!(meta.get("request_id").and_then(|v| v.as_str()), Some(request_id_hex.as_str()),);
    assert_eq!(
        meta.get("expected_size").and_then(|v| v.as_str()),
        Some(expected_size_str.as_str()),
    );
    assert!(
        meta.get("started_at").and_then(|v| v.as_str()).is_some(),
        "started_at should be present"
    );

    // Tracker should be drained
    let active = downloads.active_for_agent(agent_id).await;
    assert!(active.is_empty(), "tracker should be drained after successful close");
}

// --- Direct unit tests for download_progress_event ---

#[test]
fn download_progress_event_produces_correct_structure() {
    let event = download_progress_event(
        0xABCD,
        u32::from(DemonCommand::CommandFs),
        0x10,
        0x77,
        "C:\\data\\report.pdf",
        512,
        2048,
        "InProgress",
        &LootContext { task_id: "00000010".to_owned(), ..LootContext::default() },
    )
    .expect("should build event");

    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };

    assert_eq!(msg.info.extra.get("MiscType").and_then(|v| v.as_str()), Some("download-progress"),);
    assert_eq!(msg.info.extra.get("FileID").and_then(|v| v.as_str()), Some("00000077"),);
    assert_eq!(
        msg.info.extra.get("FileName").and_then(|v| v.as_str()),
        Some("C:\\data\\report.pdf"),
    );
    assert_eq!(msg.info.extra.get("CurrentSize").and_then(|v| v.as_str()), Some("512"),);
    assert_eq!(msg.info.extra.get("ExpectedSize").and_then(|v| v.as_str()), Some("2048"),);
    assert_eq!(msg.info.extra.get("State").and_then(|v| v.as_str()), Some("InProgress"),);
    // 前端按 TaskID 把进度事件挂到对应任务上；缺了它界面只能一直转圈。
    assert_eq!(msg.info.extra.get("TaskID").and_then(|v| v.as_str()), Some("00000010"),);

    // Message should contain the path and state
    let message = msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(message.contains("report.pdf"), "message should mention file: {message}");
    assert!(message.contains("InProgress"), "message should contain state: {message}");
}

#[test]
fn download_progress_event_started_shows_zero_current() {
    let event = download_progress_event(
        0x01,
        u32::from(DemonCommand::CommandFs),
        0x02,
        0x03,
        "C:\\flag.txt",
        0,
        1024,
        "Started",
        &LootContext::default(),
    )
    .expect("should build event");

    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse");
    };
    assert_eq!(msg.info.extra.get("State").and_then(|v| v.as_str()), Some("Started"),);
    assert_eq!(msg.info.extra.get("CurrentSize").and_then(|v| v.as_str()), Some("0"),);
}

#[test]
fn download_progress_event_removed_state() {
    let event = download_progress_event(
        0x01,
        u32::from(DemonCommand::CommandFs),
        0x02,
        0x03,
        "C:\\fail.bin",
        100,
        500,
        "Removed",
        &LootContext::default(),
    )
    .expect("should build event");

    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse");
    };
    assert_eq!(msg.info.extra.get("State").and_then(|v| v.as_str()), Some("Removed"),);
}

// --- 落库回归：master 文件页轮询 REST，不订阅 WebSocket ---

/// 下载完成回执必须写入 `agent_responses`。
///
/// 只广播 `download_complete_event` 时，`GET /agents/{id}/output` 永远看不到
/// 终态，界面会一直等到超时（本轮 UI 下载失败的根因）。
#[tokio::test]
async fn download_completion_is_persisted_for_rest_polling() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    registry.insert(stub_agent(0xFA04)).await.expect("insert agent");
    let agent_id = 0xFA04;
    let file_id = 0x43;
    let request_id = 0xDE;
    let remote_path = "C:\\Users\\admin\\report.txt";
    let chunk_data = b"persisted-download";
    let expected_size = chunk_data.len() as u64;

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(file_id, expected_size, remote_path),
    )
    .await
    .expect("open should succeed");
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_write_payload(file_id, chunk_data),
    )
    .await
    .expect("write should succeed");
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_close_payload(file_id, 0),
    )
    .await
    .expect("close should succeed");

    let rows = db.agent_responses().list_for_agent(agent_id).await.expect("list responses");
    let expected_message = format!("Finished download of file: {remote_path}");
    let row = rows
        .iter()
        .find(|r| r.message == expected_message)
        .expect("完成回执必须落库，否则 master 传输历史轮询不到");
    assert_eq!(row.response_type, "Good");
    assert_eq!(row.request_id, request_id);
    // 任务队列里没有对应 job 时，用 request_id 补齐 task_id，与 REST 下发的编号一致。
    assert_eq!(row.task_id.as_deref(), Some("000000DE"));
}

// --- Direct unit tests for download_complete_event ---

#[test]
fn download_complete_event_encodes_data_and_path() {
    let state = DownloadState {
        request_id: 0x10,
        task_id: String::new(),
        remote_path: "C:\\loot\\secrets.zip".to_owned(),
        expected_size: 4,
        received_bytes: 4,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-03-17T12:00:00Z".to_owned(),
    };

    let event = download_complete_event(
        0xBBBB,
        u32::from(DemonCommand::CommandFs),
        0x10,
        0x55,
        &state,
        &LootContext { task_id: "00000010".to_owned(), ..LootContext::default() },
    )
    .expect("should build event");

    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };

    assert_eq!(msg.info.extra.get("MiscType").and_then(|v| v.as_str()), Some("download"),);
    assert_eq!(msg.info.extra.get("FileID").and_then(|v| v.as_str()), Some("00000055"),);
    assert_eq!(
        msg.info.extra.get("FileName").and_then(|v| v.as_str()),
        Some("C:\\loot\\secrets.zip"),
    );

    // 文件本体已落盘，事件只回放字节数，不再携带 base64 内容
    assert!(!msg.info.extra.contains_key("MiscData"), "MiscData 已移除");
    assert!(!msg.info.extra.contains_key("MiscData2"), "MiscData2 已移除");
    assert_eq!(
        msg.info.extra.get("SizeBytes").and_then(|v| v.as_str()),
        Some("4"),
        "SizeBytes 应为已接收字节数"
    );

    // Kind should be "Good"
    let kind = msg.info.extra.get("Type").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(kind, "Good");
    // 完成事件同样必须带 TaskID，否则前端等不到终态。
    assert_eq!(msg.info.extra.get("TaskID").and_then(|v| v.as_str()), Some("00000010"),);
}

#[test]
fn download_complete_event_empty_data() {
    let state = DownloadState {
        request_id: 0x01,
        task_id: String::new(),
        remote_path: "C:\\empty.bin".to_owned(),
        expected_size: 0,
        received_bytes: 0,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-03-17T00:00:00Z".to_owned(),
    };

    let event = download_complete_event(
        0x01,
        u32::from(DemonCommand::CommandFs),
        0x01,
        0x01,
        &state,
        &LootContext::default(),
    )
    .expect("should build event");

    let OperatorMessage::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse");
    };

    assert_eq!(
        msg.info.extra.get("SizeBytes").and_then(|v| v.as_str()),
        Some("0"),
        "零字节下载的 SizeBytes 应为 0"
    );
}

// --- Direct unit tests for persist_download ---

#[tokio::test]
async fn persist_download_extracts_filename_from_windows_path() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    registry.insert(stub_agent(0xAA)).await.expect("insert agent");
    let state = DownloadState {
        request_id: 0x10,
        task_id: String::new(),
        remote_path: "C:\\Users\\admin\\Desktop\\flag.txt".to_owned(),
        expected_size: 5,
        received_bytes: 5,
        spool_path: write_spool(b"hello").await,
        started_at: "2026-03-17T12:00:00Z".to_owned(),
    };
    let context = LootContext::default();

    let record =
        persist_download(&db, 0xAA, 0x42, &state, &context).await.expect("persist should succeed");

    assert_eq!(record.name, "flag.txt");
    assert_eq!(record.kind, "download");
    assert_eq!(record.file_path.as_deref(), Some("C:\\Users\\admin\\Desktop\\flag.txt"),);
    assert_eq!(record.size_bytes, Some(5));
    let stored_path = record.storage_path.as_deref().expect("storage_path 应存在");
    assert_eq!(tokio::fs::read(stored_path).await.expect("读取产物"), b"hello");
    assert!(record.id.is_some(), "should have a database-assigned ID");
}

#[tokio::test]
async fn persist_download_extracts_filename_from_unix_path() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    registry.insert(stub_agent(0xBB)).await.expect("insert agent");
    let state = DownloadState {
        request_id: 0x20,
        task_id: String::new(),
        remote_path: "/home/user/docs/report.pdf".to_owned(),
        expected_size: 3,
        received_bytes: 3,
        spool_path: write_spool(b"pdf").await,
        started_at: "2026-03-17T12:00:00Z".to_owned(),
    };
    let context = LootContext::default();

    let record =
        persist_download(&db, 0xBB, 0x01, &state, &context).await.expect("persist should succeed");

    assert_eq!(record.name, "report.pdf");
}

#[tokio::test]
async fn persist_download_bare_filename_no_separators() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    registry.insert(stub_agent(0xCC)).await.expect("insert agent");
    let state = DownloadState {
        request_id: 0x30,
        task_id: String::new(),
        remote_path: "standalone.exe".to_owned(),
        expected_size: 2,
        received_bytes: 2,
        spool_path: write_spool(b"MZ").await,
        started_at: "2026-03-17T12:00:00Z".to_owned(),
    };
    let context = LootContext::default();

    let record =
        persist_download(&db, 0xCC, 0x02, &state, &context).await.expect("persist should succeed");

    assert_eq!(record.name, "standalone.exe");
}

#[tokio::test]
async fn persist_download_metadata_includes_file_id_and_timestamps() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    registry.insert(stub_agent(0xDD)).await.expect("insert agent");
    let state = DownloadState {
        request_id: 0xFF,
        task_id: String::new(),
        remote_path: "C:\\meta.bin".to_owned(),
        expected_size: 999,
        received_bytes: 10,
        spool_path: write_spool(&[0u8; 10]).await,
        started_at: "2026-03-17T08:30:00Z".to_owned(),
    };
    let context = LootContext::default();

    let record =
        persist_download(&db, 0xDD, 0x88, &state, &context).await.expect("persist should succeed");

    let meta = record.metadata.as_ref().expect("metadata should be present");
    assert_eq!(meta.get("file_id").and_then(|v| v.as_str()), Some("00000088"),);
    assert_eq!(meta.get("request_id").and_then(|v| v.as_str()), Some("FF"),);
    assert_eq!(meta.get("expected_size").and_then(|v| v.as_str()), Some("999"),);
    assert_eq!(meta.get("started_at").and_then(|v| v.as_str()), Some("2026-03-17T08:30:00Z"),);
}

// --- Direct unit tests for take_over_spool_file ---

/// 暂存文件被移入 loot 目录后：源文件消失、落点内容一致、BLOB 为空。
#[tokio::test]
async fn take_over_spool_file_moves_content_into_loot_dir() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    registry.insert(stub_agent(0xE1)).await.expect("insert agent");

    let spool = write_spool(b"loot-bytes").await;
    let state = DownloadState {
        request_id: 0x11,
        task_id: String::new(),
        remote_path: "C:\\Users\\neo\\secret.txt".to_owned(),
        expected_size: 10,
        received_bytes: 10,
        spool_path: spool.clone(),
        started_at: "2026-03-17T09:00:00Z".to_owned(),
    };

    let target = take_over_spool_file(&db, 0xE1, 0x21, &state, "secret.txt")
        .await
        .expect("take over should succeed");

    // 落点应位于 loot 目录下，且源暂存文件已被移走。
    assert!(target.starts_with(db.loot_dir()), "落点应位于 loot 目录: {}", target.display());
    assert!(!spool.exists(), "接管后源暂存文件应被移除");
    assert_eq!(tokio::fs::read(&target).await.expect("read loot"), b"loot-bytes");
}

/// 同名文件二次落盘时不得互相覆盖，而是追加序号。
#[tokio::test]
async fn take_over_spool_file_appends_sequence_on_name_collision() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    registry.insert(stub_agent(0xE2)).await.expect("insert agent");

    // spool 是异步创建的临时文件，闭包里不能 await，先逐一建好再组装状态。
    let spool_first = write_spool(b"abc").await;
    let spool_second = write_spool(b"abc").await;
    let make_state = |request_id: u32, spool_path: std::path::PathBuf| DownloadState {
        request_id,
        task_id: String::new(),
        remote_path: "C:\\dup.bin".to_owned(),
        expected_size: 3,
        received_bytes: 3,
        spool_path,
        started_at: "2026-03-17T09:30:00Z".to_owned(),
    };

    let first = take_over_spool_file(&db, 0xE2, 0x31, &make_state(0x01, spool_first), "dup.bin")
        .await
        .expect("first take over should succeed");
    let second = take_over_spool_file(&db, 0xE2, 0x32, &make_state(0x02, spool_second), "dup.bin")
        .await
        .expect("second take over should succeed");

    assert_ne!(first, second, "同名落盘不得覆盖前一个文件");
    assert_eq!(tokio::fs::read(&first).await.expect("read first"), b"abc");
    assert_eq!(tokio::fs::read(&second).await.expect("read second"), b"abc");
}

// --- 传输历史：下载路径必须写入 ts_transfers ---

/// 下载 open → write → close(0) 之后，`ts_transfers` 必须恰好有一行并收在 success。
///
/// 修复前下载路径只广播进度、不插历史行，close 时的
/// `update_status_by_task` 匹配不到任何行，前端文件历史与 AI `file_transfer`
/// 都看不到下载记录。
#[tokio::test]
async fn download_history_records_single_row_and_success_terminal() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    registry.insert(stub_agent(0xFB01)).await.expect("insert agent");
    let mut rx = events.subscribe();
    let agent_id = 0xFB01;
    let file_id = 0x51;
    let request_id = 0xE1;
    let remote_path = "C:\\Users\\admin\\history.bin";
    let chunk = b"history-download";

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(file_id, chunk.len() as u64, remote_path),
    )
    .await
    .expect("open should succeed");
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("Started event");

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_write_payload(file_id, chunk),
    )
    .await
    .expect("write should succeed");
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("InProgress event");

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_close_payload(file_id, 0),
    )
    .await
    .expect("close should succeed");
    // close 依次广播 loot-new 与 download-complete，两条都要排掉。
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("loot-new event");
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("download-complete event");

    let rows = db
        .transfers()
        .list(&crate::database::TransferFilter { agent_id: Some(agent_id), ..Default::default() })
        .await
        .expect("list transfers");
    assert_eq!(rows.len(), 1, "下载路径必须恰好写入一条传输历史");
    let row = &rows[0];
    assert_eq!(row.direction, "download");
    assert_eq!(row.status, "success");
    assert_eq!(row.remote_path, remote_path);
    assert_eq!(row.task_id.as_deref(), Some("000000E1"));
    assert_eq!(row.size_bytes, Some(chunk.len() as i64));
    assert_eq!(row.transferred_bytes, chunk.len() as i64);
    assert!(row.finished_at.is_some(), "成功终态必须写 finished_at");
}

/// 超限触发 tracker 丢弃会话时，历史行必须就地收成 failed。
///
/// 会话被移除后不会再有 close 回调，不在超限分支收尾这一行会永远停在 running。
#[tokio::test]
async fn download_history_marks_failed_when_size_limit_drops_session() {
    let db = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(db.clone());
    let events = EventBus::default();
    let downloads = DownloadTracker::new(16);
    registry.insert(stub_agent(0xFB02)).await.expect("insert agent");
    let agent_id = 0xFB02;
    let file_id = 0x52;
    let request_id = 0xE2;
    let remote_path = "C:\\Temp\\too-big.bin";

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(file_id, 64, remote_path),
    )
    .await
    .expect("open should succeed");

    // 32 字节超过 16 字节的单下载上限；超限走事件上报，不向上抛错。
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_write_payload(file_id, &[0xAB; 32]),
    )
    .await
    .expect("size-limit rejection is reported as an event");

    let rows = db
        .transfers()
        .list(&crate::database::TransferFilter { agent_id: Some(agent_id), ..Default::default() })
        .await
        .expect("list transfers");
    assert_eq!(rows.len(), 1, "超限也要保留这一条历史并收成终态");
    let row = &rows[0];
    assert_eq!(row.status, "failed");
    let error = row.error.as_deref().unwrap_or_default();
    assert!(error.contains("size limit exceeded"), "错误信息应说明超限原因：{error}");
    assert!(row.finished_at.is_some(), "失败终态必须写 finished_at");
}

/// 同一个 task id 连续收到两次 open（回调重放）时，历史仍只有一行。
#[tokio::test]
async fn download_history_deduplicates_replayed_open() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    registry.insert(stub_agent(0xFB03)).await.expect("insert agent");
    let mut rx = events.subscribe();
    let agent_id = 0xFB03;
    let request_id = 0xE3;

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(0x61, 4, "C:\\Temp\\first.bin"),
    )
    .await
    .expect("first open should succeed");
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("Started event");

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        request_id,
        &build_download_open_payload(0x62, 8, "C:\\Temp\\replay.bin"),
    )
    .await
    .expect("replayed open should succeed");
    let _ = timeout(Duration::from_millis(50), rx.recv()).await.expect("Started event");

    let rows = db
        .transfers()
        .list(&crate::database::TransferFilter { agent_id: Some(agent_id), ..Default::default() })
        .await
        .expect("list transfers");
    assert_eq!(rows.len(), 1, "同 task id 重放 open 不应插入第二条历史");
    assert_eq!(rows[0].remote_path, "C:\\Temp\\first.bin");
}

/// HTTP open + KCP 2515 chunk/close：两条路径的 request_id 不同，终态必须对齐
/// open 写入的那一行。
///
/// 现场表现：open 走普通 HTTP（request_id 为真实任务号），chunk/close 走 KCP
/// 2515（派发层固定 request_id = 0）。修复前 close 拿 0 重算 context，得到合成
/// 的 "00000000"，更新 0 行，历史永远停在 running。
#[tokio::test]
async fn download_history_aligns_http_open_with_kcp_close() {
    let (registry, db, events, downloads) = dir_test_deps().await;
    let agent_id = 0xFB03;
    let file_id = 0x53;
    let open_request_id = 0xFE07_1D10;
    let task_id = "FE071D10";
    let remote_path = "C:\\Users\\admin\\kcp.bin";
    let chunk = b"kcp-download-payload";

    registry.insert(stub_agent(agent_id)).await.expect("insert agent");
    registry
        .enqueue_job(
            agent_id,
            Job {
                command: u32::from(DemonCommand::CommandFs),
                request_id: open_request_id,
                payload: Vec::new(),
                command_line: "download".to_owned(),
                task_id: task_id.to_owned(),
                created_at: "2026-11-22T00:00:00Z".to_owned(),
                operator: "operator".to_owned(),
            },
        )
        .await
        .expect("enqueue job");

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        open_request_id,
        &build_download_open_payload(file_id, chunk.len() as u64, remote_path),
    )
    .await
    .expect("open should succeed");

    // KCP 2515 派发层固定 request_id = 0。
    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        0,
        &build_download_write_payload(file_id, chunk),
    )
    .await
    .expect("chunk should succeed");

    handle_filesystem_callback(
        &registry,
        &db,
        &events,
        &downloads,
        agent_id,
        0,
        &build_download_close_payload(file_id, 0),
    )
    .await
    .expect("close should succeed");

    let rows = db
        .transfers()
        .list(&crate::database::TransferFilter { agent_id: Some(agent_id), ..Default::default() })
        .await
        .expect("list transfers");
    assert_eq!(rows.len(), 1, "下载路径必须恰好写入一条传输历史");
    let row = &rows[0];
    assert_eq!(row.direction, "download");
    assert_eq!(row.status, "success");
    assert_eq!(row.task_id.as_deref(), Some(task_id), "终态必须落在 open 快照的 task id 上");
    assert_eq!(row.transferred_bytes, chunk.len() as i64);
    assert!(row.finished_at.is_some(), "成功终态必须写 finished_at");
}
