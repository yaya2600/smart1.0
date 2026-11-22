//! 2530 / 2560 / 2590 / 2600 的 BOF 分片降级路径用例。
//!
//! 分片线格式是本端自定义扩展（只有 Rust agent 会发），固定小端：
//! `[0x53 u32][kind u32][seq u32][total u32][len u32][data]`。
//! 这里直接拼字节走 `handle_inline_execute_callback_with_chunks`，验证
//! 「凑齐后按原生回调体解析」这条不变量，不经过 KCP。

use std::time::Duration;

use red_cell_common::demon::{DemonTransferCommand, ScreenFrame, ScreenFrameFlags};
use red_cell_common::operator::OperatorMessage;

use super::super::assembly::handle_inline_execute_callback_with_chunks;
use super::super::bof_chunks::{
    BofChunkTracker, SL_CALLBACK_CHUNK, SL_CHUNK_KIND_INPUT, SL_CHUNK_KIND_MEMFILE,
    SL_CHUNK_KIND_SCREEN_STREAM, SL_CHUNK_KIND_TRANSFER,
};
use super::super::{DownloadState, DownloadTracker, PAYLOAD_ENDIAN, PayloadEndian};
use super::common::{add_u32, seed_agent, test_db_registry};
use crate::{EventBus, EventReceiver};

/// 测试用 agent 标识。
const AGENT_ID: u32 = 0x0000_2530;

/// 测试用请求标识。
const REQUEST_ID: u32 = 77;

/// 2590 用例专用 agent：全局帧槽按 agent 隔离，必须与其他用例错开。
const SCREEN_AGENT_ID: u32 = 0x0000_2590;

/// 「没有广播」的观察窗口：40 ms 足够 handler 全部同步逻辑跑完。
const NO_EVENT_WINDOW: Duration = Duration::from_millis(40);

/// 拼一片 `SlEmitChunk`，字段全部小端。
fn chunk_payload(kind: u32, seq: u32, total: u32, data: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    add_u32(&mut payload, SL_CALLBACK_CHUNK);
    add_u32(&mut payload, kind);
    add_u32(&mut payload, seq);
    add_u32(&mut payload, total);
    add_u32(&mut payload, u32::try_from(data.len()).expect("分片长度必须能放进 u32"));
    // 注意：不能复用 `add_bytes`，它会再写一个 u32 长度前缀，导致 `parse_chunk`
    // 读到的声明长度与剩余字节对不上。
    payload.extend_from_slice(data);
    payload
}

/// 在观察窗口内没有事件即视为「未广播」。
async fn assert_no_event(receiver: &mut EventReceiver) {
    assert!(
        tokio::time::timeout(NO_EVENT_WINDOW, receiver.recv()).await.is_err(),
        "该路径不应广播任何事件"
    );
}

/// 2530：两片重组出完整 `CommandTransfer List` 回调体，按原生格式解析。
#[tokio::test]
async fn transfer_chunks_reassemble_into_native_list_callback() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let (database, registry) = test_db_registry().await;
    seed_agent(&registry, AGENT_ID).await;

    let downloads = DownloadTracker::new(1024 * 1024);
    let file_id: u32 = 0xABCD_EF01;
    downloads
        .start(
            AGENT_ID,
            file_id,
            DownloadState {
                request_id: REQUEST_ID,
                task_id: String::new(),
                remote_path: r"C:\loot\secrets.txt".to_owned(),
                expected_size: 1000,
                received_bytes: 0,
                spool_path: std::path::PathBuf::new(),
                started_at: "2026-11-22T00:00:00Z".to_owned(),
            },
        )
        .await
        .expect("登记活动下载应成功");

    // 原生 CommandTransfer List 回调体：subcommand / file_id / progress / state。
    let mut body = Vec::new();
    add_u32(&mut body, u32::from(DemonTransferCommand::List));
    add_u32(&mut body, file_id);
    add_u32(&mut body, 500);
    add_u32(&mut body, 1);
    // 故意切在 6 字节处，让两片都不落在 u32 边界上，验证按字节拼接。
    let (head, tail) = body.split_at(6);

    let chunks = BofChunkTracker::new();
    // 外层作用域故意设成 Be（Archon 回调的默认端序）：入口必须按原始字节认出分片，
    // 内层再切回 Le，否则 callback_type 与 subcommand 都会被读反。
    let first = PAYLOAD_ENDIAN
        .scope(
            PayloadEndian::Be,
            handle_inline_execute_callback_with_chunks(
                &registry,
                &database,
                &events,
                &downloads,
                &chunks,
                AGENT_ID,
                REQUEST_ID,
                &chunk_payload(SL_CHUNK_KIND_TRANSFER, 0, 2, head),
            ),
        )
        .await;
    assert!(matches!(first, Ok(None)), "第一片不应产生回执: {first:?}");
    assert_no_event(&mut receiver).await;

    let second = PAYLOAD_ENDIAN
        .scope(
            PayloadEndian::Be,
            handle_inline_execute_callback_with_chunks(
                &registry,
                &database,
                &events,
                &downloads,
                &chunks,
                AGENT_ID,
                REQUEST_ID,
                &chunk_payload(SL_CHUNK_KIND_TRANSFER, 1, 2, tail),
            ),
        )
        .await;
    assert!(matches!(second, Ok(None)), "List 不产生应答包: {second:?}");

    let event = receiver.recv().await.expect("凑齐后应广播一条 List 回执");
    let OperatorMessage::AgentResponse(message) = event else {
        panic!("应为 AgentResponse，实际 {event:?}");
    };
    assert!(
        message.info.output.contains("secrets.txt"),
        "List 输出应含文件名；实际：{}",
        message.info.output
    );
    assert!(
        message.info.output.contains("50.00%"),
        "List 输出应显示 50.00%%；实际：{}",
        message.info.output
    );
}

/// 2560：单片重组后按原生 memfile 回执落事件。
#[tokio::test]
async fn memfile_chunk_broadcasts_registration_result() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let (database, registry) = test_db_registry().await;
    seed_agent(&registry, AGENT_ID).await;
    let downloads = DownloadTracker::new(1024 * 1024);
    let chunks = BofChunkTracker::new();

    // 原生 memfile 回调体：mem_file_id u32 + success u32（非零为真）。
    let mut body = Vec::new();
    add_u32(&mut body, 0x1234);
    add_u32(&mut body, 1);

    let result = handle_inline_execute_callback_with_chunks(
        &registry,
        &database,
        &events,
        &downloads,
        &chunks,
        AGENT_ID,
        REQUEST_ID,
        &chunk_payload(SL_CHUNK_KIND_MEMFILE, 0, 1, &body),
    )
    .await;
    assert!(matches!(result, Ok(None)), "memfile 不产生应答包: {result:?}");

    let event = receiver.recv().await.expect("应广播 memfile 回执");
    let OperatorMessage::AgentResponse(message) = event else {
        panic!("应为 AgentResponse，实际 {event:?}");
    };
    let extra = &message.info.extra;
    assert_eq!(
        extra.get("Type"),
        Some(&serde_json::Value::String("Good".to_owned())),
        "注册成功应为 Good"
    );
    let text = extra.get("Message").and_then(|value| value.as_str()).unwrap_or_default();
    assert!(text.contains("registered successfully"), "Message 应说明注册成功；实际：{text}");
}

/// 2590：两片重组出完整屏幕帧，进入全局帧槽，不广播、不落库。
#[tokio::test]
async fn screen_stream_chunks_reassemble_into_frame_sink() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let (database, registry) = test_db_registry().await;
    seed_agent(&registry, SCREEN_AGENT_ID).await;
    let downloads = DownloadTracker::new(1024 * 1024);
    let chunks = BofChunkTracker::new();

    let frame = ScreenFrame {
        frame_seq: 7,
        capture_ts_us: 1_000_000,
        flags: ScreenFrameFlags::keyframe(),
        fragment_index: 0,
        fragment_total: 1,
        payload: b"\x00\x00\x00\x01\x65fake-h264-slice".to_vec(),
    };
    let body = frame.encode().expect("测试帧应可编码");
    // 故意切在奇数字节，验证跨分片按字节拼接，不依赖 u32 对齐。
    let split_at = body.len() / 2 + 1;
    let (head, tail) = body.split_at(split_at);

    let first = handle_inline_execute_callback_with_chunks(
        &registry,
        &database,
        &events,
        &downloads,
        &chunks,
        SCREEN_AGENT_ID,
        REQUEST_ID,
        &chunk_payload(SL_CHUNK_KIND_SCREEN_STREAM, 0, 2, head),
    )
    .await;
    assert!(matches!(first, Ok(None)), "第一片不应产生回执: {first:?}");

    let second = handle_inline_execute_callback_with_chunks(
        &registry,
        &database,
        &events,
        &downloads,
        &chunks,
        SCREEN_AGENT_ID,
        REQUEST_ID,
        &chunk_payload(SL_CHUNK_KIND_SCREEN_STREAM, 1, 2, tail),
    )
    .await;
    assert!(matches!(second, Ok(None)), "凑齐后也应安静返回: {second:?}");

    let latest = crate::FrameSink::global().latest(SCREEN_AGENT_ID).expect("凑齐后应写入全局帧槽");
    assert_eq!(latest.frame_seq, frame.frame_seq);
    assert_eq!(latest.payload, frame.payload);

    assert_no_event(&mut receiver).await;
    let rows =
        database.agent_responses().list_for_agent(SCREEN_AGENT_ID).await.expect("读取落库回执");
    assert!(rows.is_empty(), "2590 不应写 agent_responses");
}

/// 2600：空回执是常态，安静消费，不广播。
#[tokio::test]
async fn input_chunk_ack_is_silent() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let (database, registry) = test_db_registry().await;
    seed_agent(&registry, AGENT_ID).await;
    let downloads = DownloadTracker::new(1024 * 1024);
    let chunks = BofChunkTracker::new();

    let result = handle_inline_execute_callback_with_chunks(
        &registry,
        &database,
        &events,
        &downloads,
        &chunks,
        AGENT_ID,
        REQUEST_ID,
        &chunk_payload(SL_CHUNK_KIND_INPUT, 0, 1, &[]),
    )
    .await;
    assert!(matches!(result, Ok(None)), "2600 应安静返回: {result:?}");
    assert_no_event(&mut receiver).await;
}
