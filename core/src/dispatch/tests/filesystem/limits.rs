//! Tests for download size limits, concurrent limits, and DownloadTracker construction.

use super::*;

#[tokio::test]
async fn builtin_beacon_file_callbacks_surface_over_limit_as_error_event()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    registry.insert(sample_agent_info(0xABCD_EF41, test_key(0x11), test_iv(0x22))).await?;
    let dispatcher = CommandDispatcher::with_builtin_handlers_and_max_download_bytes(
        registry,
        events,
        database.clone(),
        sockets,
        4,
    );

    let file_id = 0x92_u32;
    let mut open_header = Vec::new();
    open_header.extend_from_slice(&file_id.to_be_bytes());
    open_header.extend_from_slice(&8_u32.to_be_bytes());
    open_header.extend_from_slice(b"C:\\Windows\\Temp\\oversized.txt");
    let mut open = Vec::new();
    add_u32(&mut open, u32::from(DemonCallback::File));
    add_bytes(&mut open, &open_header);
    dispatcher.dispatch(0xABCD_EF41, u32::from(DemonCommand::BeaconOutput), 0x77, &open).await?;

    // Chunk that exceeds the 4-byte cap — must succeed (not propagate error).
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&file_id.to_be_bytes());
    chunk.extend_from_slice(b"12345");
    let mut write = Vec::new();
    add_u32(&mut write, u32::from(DemonCallback::FileWrite));
    add_bytes(&mut write, &chunk);
    dispatcher
        .dispatch(0xABCD_EF41, u32::from(DemonCommand::BeaconOutput), 0x77, &write)
        .await
        .expect("oversized beacon chunk should not propagate as dispatch error");

    // Open event (download-progress "Started").
    let open_event = receiver.recv().await.ok_or("missing beacon open event")?;
    let OperatorMessage::AgentResponse(open_message) = open_event else {
        panic!("expected beacon open response");
    };
    assert_eq!(
        open_message.info.extra.get("MiscType"),
        Some(&Value::String("download-progress".to_owned()))
    );

    // Error event surfaced to operator.
    let error_event = receiver.recv().await.ok_or("missing error event")?;
    let OperatorMessage::AgentResponse(error_message) = error_event else {
        panic!("expected AgentResponse error event");
    };
    assert_eq!(error_message.info.extra.get("Type"), Some(&Value::String("Error".to_owned())));
    let msg = error_message.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg.contains("limit exceeded"), "error message should mention limit exceeded: {msg}");

    // No loot must have been persisted.
    assert!(database.loot().list_for_agent(0xABCD_EF41).await?.is_empty());

    // Close packet is harmless (download already removed from tracker).
    let mut close = Vec::new();
    add_u32(&mut close, u32::from(DemonCallback::FileClose));
    add_bytes(&mut close, &file_id.to_be_bytes());
    assert_eq!(
        dispatcher
            .dispatch(0xABCD_EF41, u32::from(DemonCommand::BeaconOutput), 0x77, &close)
            .await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn builtin_filesystem_download_handler_surfaces_concurrent_limit_as_error_event()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    registry.insert(sample_agent_info(0xABCD_EF70, test_key(0x11), test_iv(0x22))).await?;
    let tracker = DownloadTracker::new(1024 * 1024).with_max_concurrent_per_agent(1);
    let dispatcher = CommandDispatcher::with_builtin_handlers_and_downloads(
        registry,
        events,
        database.clone(),
        sockets,
        tracker,
        DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        false,
        DemonInitSecretConfig::None,
    );

    let file_id_1 = 0xB1_u32;
    let file_id_2 = 0xB2_u32;

    // Open first download — must succeed.
    let mut open1 = Vec::new();
    add_u32(&mut open1, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut open1, 0);
    add_u32(&mut open1, file_id_1);
    add_u64(&mut open1, 16);
    add_utf16(&mut open1, "C:\\Temp\\first.bin");
    dispatcher.dispatch(0xABCD_EF70, u32::from(DemonCommand::CommandFs), 0x99, &open1).await?;

    // Open second download while first is still active — concurrent limit exceeded.
    // Must return Ok(()) (error is surfaced as event, not propagated).
    let mut open2 = Vec::new();
    add_u32(&mut open2, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut open2, 0);
    add_u32(&mut open2, file_id_2);
    add_u64(&mut open2, 16);
    add_utf16(&mut open2, "C:\\Temp\\second.bin");
    dispatcher
        .dispatch(0xABCD_EF70, u32::from(DemonCommand::CommandFs), 0x99, &open2)
        .await
        .expect("concurrent-limit rejection must not propagate as dispatch error");

    // First event: download-progress "Started" for the first file.
    let open_event = receiver.recv().await.ok_or("missing open event")?;
    let OperatorMessage::AgentResponse(open_message) = open_event else {
        panic!("expected AgentResponse for first download open");
    };
    assert_eq!(
        open_message.info.extra.get("MiscType"),
        Some(&Value::String("download-progress".to_owned()))
    );

    // Second event: error event for the concurrent-limit rejection.
    let error_event = receiver.recv().await.ok_or("missing error event")?;
    let OperatorMessage::AgentResponse(error_message) = error_event else {
        panic!("expected AgentResponse error event for concurrent-limit rejection");
    };
    assert_eq!(error_message.info.extra.get("Type"), Some(&Value::String("Error".to_owned())));
    let msg = error_message.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg.contains("limit exceeded"), "error message should mention limit exceeded: {msg}");

    // No loot persisted (neither download completed).
    assert!(database.loot().list_for_agent(0xABCD_EF70).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn builtin_beacon_file_callbacks_surface_concurrent_limit_as_error_event()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    registry.insert(sample_agent_info(0xABCD_EF71, test_key(0x11), test_iv(0x22))).await?;
    let tracker = DownloadTracker::new(1024 * 1024).with_max_concurrent_per_agent(1);
    let dispatcher = CommandDispatcher::with_builtin_handlers_and_downloads(
        registry,
        events,
        database.clone(),
        sockets,
        tracker,
        DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        false,
        DemonInitSecretConfig::None,
    );

    let file_id_1 = 0xC1_u32;
    let file_id_2 = 0xC2_u32;

    // Open first beacon file download — must succeed.
    let mut open_header1 = Vec::new();
    open_header1.extend_from_slice(&file_id_1.to_be_bytes());
    open_header1.extend_from_slice(&16_u32.to_be_bytes());
    open_header1.extend_from_slice(b"C:\\Windows\\Temp\\first.txt");
    let mut open1 = Vec::new();
    add_u32(&mut open1, u32::from(DemonCallback::File));
    add_bytes(&mut open1, &open_header1);
    dispatcher.dispatch(0xABCD_EF71, u32::from(DemonCommand::BeaconOutput), 0x77, &open1).await?;

    // Open second beacon file download while first is active — concurrent limit exceeded.
    // Must return Ok(()) (error is surfaced as event, not propagated).
    let mut open_header2 = Vec::new();
    open_header2.extend_from_slice(&file_id_2.to_be_bytes());
    open_header2.extend_from_slice(&16_u32.to_be_bytes());
    open_header2.extend_from_slice(b"C:\\Windows\\Temp\\second.txt");
    let mut open2 = Vec::new();
    add_u32(&mut open2, u32::from(DemonCallback::File));
    add_bytes(&mut open2, &open_header2);
    dispatcher
        .dispatch(0xABCD_EF71, u32::from(DemonCommand::BeaconOutput), 0x77, &open2)
        .await
        .expect("concurrent-limit rejection must not propagate as dispatch error");

    // First event: download-progress "Started" for the first file.
    let open_event = receiver.recv().await.ok_or("missing beacon open event")?;
    let OperatorMessage::AgentResponse(open_message) = open_event else {
        panic!("expected AgentResponse for first beacon file open");
    };
    assert_eq!(
        open_message.info.extra.get("MiscType"),
        Some(&Value::String("download-progress".to_owned()))
    );

    // Second event: error event for the concurrent-limit rejection.
    let error_event = receiver.recv().await.ok_or("missing error event")?;
    let OperatorMessage::AgentResponse(error_message) = error_event else {
        panic!("expected AgentResponse error event for concurrent-limit rejection");
    };
    assert_eq!(error_message.info.extra.get("Type"), Some(&Value::String("Error".to_owned())));
    let msg = error_message.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg.contains("limit exceeded"), "error message should mention limit exceeded: {msg}");

    // No loot persisted (neither download completed).
    assert!(database.loot().list_for_agent(0xABCD_EF71).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn with_builtin_handlers_and_max_download_bytes_happy_path()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    registry.insert(sample_agent_info(0xABCD_EF60, test_key(0x11), test_iv(0x22))).await?;
    let dispatcher = CommandDispatcher::with_builtin_handlers_and_max_download_bytes(
        registry,
        events,
        database.clone(),
        sockets,
        512,
    );

    let file_id = 0xA1_u32;
    let content = b"small-payload";

    // Open
    let mut open = Vec::new();
    add_u32(&mut open, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut open, 0);
    add_u32(&mut open, file_id);
    add_u64(&mut open, u64::try_from(content.len())?);
    add_utf16(&mut open, "C:\\Temp\\small.bin");
    dispatcher.dispatch(0xABCD_EF60, u32::from(DemonCommand::CommandFs), 0x99, &open).await?;

    // Write (13 bytes < 512 ceiling)
    let mut write = Vec::new();
    add_u32(&mut write, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut write, 1);
    add_u32(&mut write, file_id);
    add_bytes(&mut write, content);
    dispatcher.dispatch(0xABCD_EF60, u32::from(DemonCommand::CommandFs), 0x99, &write).await?;

    // Close
    let mut close = Vec::new();
    add_u32(&mut close, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut close, 2);
    add_u32(&mut close, file_id);
    add_u32(&mut close, 0);
    dispatcher.dispatch(0xABCD_EF60, u32::from(DemonCommand::CommandFs), 0x99, &close).await?;

    // Drain events: open, progress, loot, completion
    let _open_event = receiver.recv().await.ok_or("missing open event")?;
    let _progress_event = receiver.recv().await.ok_or("missing progress event")?;
    let loot_event = receiver.recv().await.ok_or("missing loot event")?;
    let _done_event = receiver.recv().await.ok_or("missing completion event")?;

    let OperatorMessage::AgentResponse(loot_message) = loot_event else {
        panic!("expected loot event");
    };
    assert_eq!(
        loot_message.info.extra.get("MiscType"),
        Some(&Value::String("loot-new".to_owned()))
    );

    let loot = database.loot().list_for_agent(0xABCD_EF60).await?;
    assert_eq!(loot.len(), 1);
    assert_eq!(loot[0].kind, "download");
    assert_eq!(loot[0].file_path.as_deref(), Some("C:\\Temp\\small.bin"));
    assert_eq!(loot[0].data, None, "文件本体已落盘，BLOB 列应为空");
    let stored = loot[0].storage_path.as_deref().expect("storage_path 应存在");
    assert_eq!(tokio::fs::read(stored).await?, content.as_slice());
    Ok(())
}

#[tokio::test]
async fn with_builtin_handlers_and_max_download_bytes_ceiling_exceeded()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    registry.insert(sample_agent_info(0xABCD_EF61, test_key(0x11), test_iv(0x22))).await?;
    let dispatcher = CommandDispatcher::with_builtin_handlers_and_max_download_bytes(
        registry,
        events,
        database.clone(),
        sockets,
        8,
    );

    let file_id = 0xA2_u32;

    // Open
    let mut open = Vec::new();
    add_u32(&mut open, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut open, 0);
    add_u32(&mut open, file_id);
    add_u64(&mut open, 32);
    add_utf16(&mut open, "C:\\Temp\\big.bin");
    dispatcher.dispatch(0xABCD_EF61, u32::from(DemonCommand::CommandFs), 0x99, &open).await?;

    // Write chunk that exceeds ceiling (9 bytes > 8) — must succeed, error surfaced as event.
    let mut write = Vec::new();
    add_u32(&mut write, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut write, 1);
    add_u32(&mut write, file_id);
    add_bytes(&mut write, b"123456789");
    dispatcher
        .dispatch(0xABCD_EF61, u32::from(DemonCommand::CommandFs), 0x99, &write)
        .await
        .expect("oversized chunk should not propagate as dispatch error");

    // Subsequent write for the same file_id hits InvalidCallbackPayload (download dropped).
    let mut write2 = Vec::new();
    add_u32(&mut write2, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut write2, 1);
    add_u32(&mut write2, file_id);
    add_bytes(&mut write2, b"ab");
    let error2 =
        dispatcher.dispatch(0xABCD_EF61, u32::from(DemonCommand::CommandFs), 0x99, &write2).await;
    assert!(error2.is_err(), "writes after drop should be rejected with protocol error");

    // Drain: open event, then error event for the oversized chunk.
    let _open_event = receiver.recv().await.ok_or("missing open event")?;
    let error_event = receiver.recv().await.ok_or("missing error event")?;
    let OperatorMessage::AgentResponse(error_msg) = error_event else {
        panic!("expected AgentResponse error event");
    };
    assert_eq!(error_msg.info.extra.get("Type"), Some(&Value::String("Error".to_owned())));
    // No further events (write2 errors without events).
    assert!(
        timeout(Duration::from_millis(50), receiver.recv()).await.is_err(),
        "no further events after drop"
    );

    assert!(database.loot().list_for_agent(0xABCD_EF61).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn with_builtin_handlers_and_max_download_bytes_zero_ceiling()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    registry.insert(sample_agent_info(0xABCD_EF62, test_key(0x11), test_iv(0x22))).await?;
    let dispatcher = CommandDispatcher::with_builtin_handlers_and_max_download_bytes(
        registry,
        events,
        database.clone(),
        sockets,
        0,
    );

    let file_id = 0xA3_u32;

    // Open succeeds (start does not enforce the cap)
    let mut open = Vec::new();
    add_u32(&mut open, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut open, 0);
    add_u32(&mut open, file_id);
    add_u64(&mut open, 1);
    add_utf16(&mut open, "C:\\Temp\\zero.bin");
    dispatcher.dispatch(0xABCD_EF62, u32::from(DemonCommand::CommandFs), 0x99, &open).await?;

    // Even a single byte write should be surfaced as error event with ceiling=0.
    let mut write = Vec::new();
    add_u32(&mut write, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut write, 1);
    add_u32(&mut write, file_id);
    add_bytes(&mut write, b"x");
    dispatcher
        .dispatch(0xABCD_EF62, u32::from(DemonCommand::CommandFs), 0x99, &write)
        .await
        .expect("zero-ceiling write should not propagate as dispatch error");

    // Drain: open event, then error event.
    let _open_event = receiver.recv().await.ok_or("missing open event")?;
    let error_event = receiver.recv().await.ok_or("missing error event")?;
    let OperatorMessage::AgentResponse(error_msg) = error_event else {
        panic!("expected AgentResponse error event");
    };
    assert_eq!(error_msg.info.extra.get("Type"), Some(&Value::String("Error".to_owned())));

    assert!(database.loot().list_for_agent(0xABCD_EF62).await?.is_empty());
    Ok(())
}

// -----------------------------------------------------------------
// DownloadTracker::from_max_download_bytes
// -----------------------------------------------------------------

#[test]
fn download_tracker_from_max_download_bytes_normal_value() {
    let tracker = DownloadTracker::from_max_download_bytes(1024);
    assert_eq!(tracker.max_download_bytes, 1024);
    assert_eq!(tracker.max_total_download_bytes, 1024 * DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER,);
}

#[test]
fn download_tracker_from_max_download_bytes_saturates_large_u64() {
    // A value larger than usize::MAX (on any platform) must saturate to usize::MAX.
    let huge: u64 = u64::MAX;
    let tracker = DownloadTracker::from_max_download_bytes(huge);

    // The per-file cap saturates to usize::MAX.
    assert_eq!(tracker.max_download_bytes, usize::MAX);
    // The aggregate cap is at least the per-file cap (saturating_mul overflows to
    // usize::MAX, and .max() ensures it is >= max_download_bytes).
    assert!(tracker.max_total_download_bytes >= tracker.max_download_bytes);
}

#[test]
fn download_tracker_from_max_download_bytes_zero() {
    let tracker = DownloadTracker::from_max_download_bytes(0);
    assert_eq!(tracker.max_download_bytes, 0);
    // 0 * multiplier = 0, .max(0) = 0
    assert_eq!(tracker.max_total_download_bytes, 0);
}

#[test]
fn download_tracker_from_max_download_bytes_one() {
    let tracker = DownloadTracker::from_max_download_bytes(1);
    assert_eq!(tracker.max_download_bytes, 1);
    assert_eq!(tracker.max_total_download_bytes, DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER,);
}

// -----------------------------------------------------------------
// DownloadTracker::append 锁外落盘
// -----------------------------------------------------------------

/// 锁外落盘后，同一会话的多个 chunk 仍按到达顺序追加到暂存文件。
#[tokio::test]
async fn append_writes_chunks_to_spool_in_arrival_order() -> Result<(), Box<dyn std::error::Error>>
{
    let tracker = DownloadTracker::new(1024);
    let state = DownloadState {
        request_id: 0x11,
        task_id: "task-order".to_owned(),
        remote_path: "C:\\Temp\\order.bin".to_owned(),
        expected_size: 6,
        received_bytes: 0,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-11-26T00:00:00Z".to_owned(),
    };
    tracker.start(0xAAAA_BBBB, 0x77, state).await?;

    let first = tracker.append(0xAAAA_BBBB, 0x77, b"abc").await?;
    assert_eq!(first.received_bytes, 3);
    assert_eq!(tracker.buffered_bytes().await, 3);

    let second = tracker.append(0xAAAA_BBBB, 0x77, b"def").await?;
    assert_eq!(second.received_bytes, 6);
    let spool_path = second.spool_path.clone();
    assert_eq!(tokio::fs::read(&spool_path).await?, b"abcdef");

    let finished = tracker.finish(0xAAAA_BBBB, 0x77).await;
    assert!(finished.is_some());
    let _ = tokio::fs::remove_file(&spool_path).await;
    assert_eq!(tracker.buffered_bytes().await, 0);
    Ok(())
}

/// 暂存文件打不开（被外力删掉）时，本 chunk 报 DownloadSpool，并把会话连同额度一起摘掉。
#[tokio::test]
async fn append_spool_write_failure_drops_session() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = DownloadTracker::new(1024);
    let state = DownloadState {
        request_id: 0x12,
        task_id: "task-fail".to_owned(),
        remote_path: "C:\\Temp\\fail.bin".to_owned(),
        expected_size: 0,
        received_bytes: 0,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-11-26T00:00:00Z".to_owned(),
    };
    tracker.start(0xAAAA_BCCC, 0x78, state).await?;
    let spool_path =
        tracker.state_of(0xAAAA_BCCC, 0x78).await.ok_or("missing tracked download")?.spool_path;
    tokio::fs::remove_file(&spool_path).await?;

    let error = tracker.append(0xAAAA_BCCC, 0x78, b"xyz").await;
    assert!(
        matches!(
            error,
            Err(CommandDispatchError::DownloadSpool { agent_id: 0xAAAA_BCCC, file_id: 0x78, .. })
        ),
        "expected DownloadSpool error, got {error:?}"
    );
    assert!(tracker.state_of(0xAAAA_BCCC, 0x78).await.is_none());
    assert_eq!(tracker.buffered_bytes().await, 0);
    Ok(())
}

/// 并发 append 同一文件时，每个 chunk 整块写入，字节计数与文件长度一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_keep_chunks_intact() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = DownloadTracker::new(4096);
    let state = DownloadState {
        request_id: 0x21,
        task_id: "task-concurrent".to_owned(),
        remote_path: "C:\\Temp\\concurrent.bin".to_owned(),
        expected_size: 64,
        received_bytes: 0,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-11-26T00:00:00Z".to_owned(),
    };
    tracker.start(0xAAAA_CCCC, 0x79, state).await?;
    let spool_path =
        tracker.state_of(0xAAAA_CCCC, 0x79).await.ok_or("missing tracked download")?.spool_path;

    let mut handles = Vec::new();
    for index in 0u8..16 {
        let tracker = tracker.clone();
        handles.push(tokio::spawn(async move {
            let chunk = [index; 4];
            tracker.append(0xAAAA_CCCC, 0x79, &chunk).await
        }));
    }
    for handle in handles {
        handle.await??;
    }

    let content = tokio::fs::read(&spool_path).await?;
    assert_eq!(content.len(), 64);
    // 每个 4 字节块必须完整来自同一次 append，不能被别的 chunk 切开。
    for block in content.as_chunks::<4>().0 {
        assert!(block.iter().all(|byte| *byte == block[0]), "chunk 被撕裂: {block:?}");
    }
    let finished = tracker.finish(0xAAAA_CCCC, 0x79).await;
    assert_eq!(finished.map(|state| state.received_bytes), Some(64));
    let _ = tokio::fs::remove_file(&spool_path).await;
    Ok(())
}

/// finish 摘掉会话后，迟到的 append 报 not opened，且不留下孤儿写闸。
#[tokio::test]
async fn append_after_finish_reports_not_opened() -> Result<(), Box<dyn std::error::Error>> {
    let tracker = DownloadTracker::new(1024);
    let state = DownloadState {
        request_id: 0x22,
        task_id: "task-late".to_owned(),
        remote_path: "C:\\Temp\\late.bin".to_owned(),
        expected_size: 0,
        received_bytes: 0,
        spool_path: std::path::PathBuf::new(),
        started_at: "2026-11-26T00:00:00Z".to_owned(),
    };
    tracker.start(0xAAAA_DDDD, 0x7A, state).await?;
    let spool_path =
        tracker.state_of(0xAAAA_DDDD, 0x7A).await.ok_or("missing tracked download")?.spool_path;

    let finished = tracker.finish(0xAAAA_DDDD, 0x7A).await;
    assert!(finished.is_some());
    assert_eq!(tracker.gate_count().await, 0);

    let error = tracker.append(0xAAAA_DDDD, 0x7A, b"tail").await;
    assert!(matches!(error, Err(CommandDispatchError::InvalidCallbackPayload { .. })));
    assert_eq!(tracker.buffered_bytes().await, 0);
    let _ = tokio::fs::remove_file(&spool_path).await;
    Ok(())
}
