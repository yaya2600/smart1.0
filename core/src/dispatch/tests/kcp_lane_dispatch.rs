//! KCP lane 通道消息派发用例。
//!
//! 这里验证两件事：通道头拆解只认 2515 / 2530 / 2560 / 2600 四个已登记通道；
//! 拆出的正文被原样交给原生 handler，落库与广播结果与 TCP 回调路径一致。
//! 用例不经过真实 UDP socket，直接调 `dispatch_kcp_message`。

use std::time::Duration;

use red_cell_common::demon::{DemonFilesystemCommand, DemonTransferCommand};
use red_cell_common::operator::OperatorMessage;

use super::super::{DownloadState, DownloadTracker};
use super::common::{add_u32, sample_agent_info, test_iv, test_key};
use crate::screen_udp::KcpDataPlane;
use crate::screen_udp_kcp_dispatch::{
    KCP_CHANNEL_V2_FLAG, KcpChannelMessageError, dispatch_kcp_message, split_kcp_channel_message,
};
use crate::{AgentRegistry, Database, EventBus};

/// 测试用 agent 标识。
const AGENT_ID: u32 = 0x0000_2530;

/// v1 通道头没有 request_id 字段，拆头时一律补 0。
const KCP_REQUEST_ID: u32 = 0;

/// 「没有广播」的观察窗口：40 ms 足够 handler 全部同步逻辑跑完。
const NO_EVENT_WINDOW: Duration = Duration::from_millis(40);

/// 构造一个只用内存库的数据面：先注册测试 agent，下载表容量 1 MiB。
///
/// 2515 / 2530 的下载回调要落库，所以不能再用裸 DownloadTracker；
/// 而 `ts_agent_responses` 对 `ts_agents` 有外键，agent 必须先注册进库。
async fn test_plane(events: EventBus) -> KcpDataPlane {
    let database = Database::connect_in_memory().await.expect("内存库应可连接");
    let registry = AgentRegistry::new(database.clone());
    registry
        .insert(sample_agent_info(AGENT_ID, test_key(0x11), test_iv(0x22)))
        .await
        .expect("测试 agent 应能注册");
    KcpDataPlane { events, downloads: DownloadTracker::new(1024 * 1024), registry, database }
}

/// 拼一条 v1 KCP 通道消息：u32 小端通道号 + 原生回调体。
fn channel_message(channel: u32, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    add_u32(&mut message, channel);
    message.extend_from_slice(body);
    message
}

/// 拼一条 v2 KCP 通道消息：`[chan|FLAG][request_id][body]`，各字段小端。
fn channel_message_v2(channel: u32, request_id: u32, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    add_u32(&mut message, channel | KCP_CHANNEL_V2_FLAG);
    add_u32(&mut message, request_id);
    message.extend_from_slice(body);
    message
}

/// 通道头拆解：合法通道放行，短包与未知通道各自报错。
#[test]
fn split_kcp_channel_message_rejects_short_and_unknown() {
    let message = channel_message(2530, b"body");
    let (channel, request_id, payload) =
        split_kcp_channel_message(&message).expect("2530 是已登记通道，应拆头成功");
    assert_eq!(channel, 2530);
    assert_eq!(request_id, KCP_REQUEST_ID, "v1 头拆出的 request_id 应补 0");
    assert_eq!(payload, b"body");

    let short = [0x01_u8, 0x02, 0x03];
    assert!(
        matches!(
            split_kcp_channel_message(&short),
            Err(KcpChannelMessageError::TooShort { actual: 3 })
        ),
        "不足 4 字节应报 TooShort"
    );

    let unknown = channel_message(9999, b"payload");
    assert!(
        matches!(
            split_kcp_channel_message(&unknown),
            Err(KcpChannelMessageError::UnknownChannel { channel: 9999 })
        ),
        "未登记通道应报 UnknownChannel"
    );

    // v2 头：通道号去掉标志位，request_id 原样返回。
    let v2 = channel_message_v2(2530, 0x2A, b"v2body");
    let (channel, request_id, payload) =
        split_kcp_channel_message(&v2).expect("2530 的 v2 头应拆开");
    assert_eq!(channel, 2530, "v2 标志位必须被剥掉");
    assert_eq!(request_id, 0x2A);
    assert_eq!(payload, b"v2body");
}

/// 未知通道即使有数据面也不得广播任何事件。
#[tokio::test]
async fn unknown_channel_is_dropped_without_event() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let plane = test_plane(events.clone()).await;

    let message = channel_message(9999, b"payload");
    dispatch_kcp_message(Some(&plane), AGENT_ID, &message).await;

    assert!(
        tokio::time::timeout(NO_EVENT_WINDOW, receiver.recv()).await.is_err(),
        "未知通道不应广播任何事件"
    );
}

/// 2530：KCP 完整消息按原生 `List` 回调体解析，回执进度与 TCP 路径一致。
#[tokio::test]
async fn transfer_list_over_kcp_reaches_native_handler() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let plane = test_plane(events.clone()).await;
    let file_id: u32 = 0xABCD_EF01;

    plane
        .downloads
        .start(
            AGENT_ID,
            file_id,
            DownloadState {
                request_id: 77,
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

    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message(2530, &body)).await;

    let event = receiver.recv().await.expect("List 回执应通过事件总线广播");
    let OperatorMessage::AgentResponse(message) = event else {
        panic!("应为 AgentResponse，实际 {event:?}");
    };
    // 回执里的 RequestID 是十六进制文本，链路层固定填 0。
    let expected_request_id = format!("{KCP_REQUEST_ID:X}");
    assert_eq!(
        message.info.extra.get("RequestID").and_then(|value| value.as_str()),
        Some(expected_request_id.as_str()),
        "KCP 通道没有 request_id 字段，回执应固定为 0"
    );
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

/// v2 头：request_id 从通道头带进原生回调，回执里不再是固定 0。
#[tokio::test]
async fn transfer_list_over_kcp_v2_carries_request_id() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let plane = test_plane(events.clone()).await;
    let file_id: u32 = 0xABCD_EF02;
    let request_id: u32 = 0x2A;

    plane
        .downloads
        .start(
            AGENT_ID,
            file_id,
            DownloadState {
                request_id,
                task_id: String::new(),
                remote_path: r"C:\loot\v2.txt".to_owned(),
                expected_size: 1000,
                received_bytes: 0,
                spool_path: std::path::PathBuf::new(),
                started_at: "2026-11-22T00:00:00Z".to_owned(),
            },
        )
        .await
        .expect("登记活动下载应成功");

    let mut body = Vec::new();
    add_u32(&mut body, u32::from(DemonTransferCommand::List));
    add_u32(&mut body, file_id);
    add_u32(&mut body, 500);
    add_u32(&mut body, 1);

    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message_v2(2530, request_id, &body))
        .await;

    let event = receiver.recv().await.expect("List 回执应通过事件总线广播");
    let OperatorMessage::AgentResponse(message) = event else {
        panic!("应为 AgentResponse，实际 {event:?}");
    };
    let expected = format!("{request_id:X}");
    assert_eq!(
        message.info.extra.get("RequestID").and_then(|value| value.as_str()),
        Some(expected.as_str()),
        "v2 头里的 request_id 应原样进回执"
    );
}

/// 2560：KCP 完整消息按原生 memfile 回执落事件。
#[tokio::test]
async fn memfile_over_kcp_broadcasts_registration_result() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let plane = test_plane(events.clone()).await;

    // 原生 memfile 回调体：mem_file_id u32 + success u32（非零为真）。
    let mut body = Vec::new();
    add_u32(&mut body, 0x1234);
    add_u32(&mut body, 1);

    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message(2560, &body)).await;

    let event = receiver.recv().await.expect("memfile 回执应通过事件总线广播");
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

/// 2600：空回执属于常态，不 panic、不广播。
#[tokio::test]
async fn screen_input_ack_over_kcp_is_silent() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let plane = test_plane(events.clone()).await;

    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message(2600, b"")).await;

    assert!(
        tokio::time::timeout(NO_EVENT_WINDOW, receiver.recv()).await.is_err(),
        "2600 空回执不应广播任何事件"
    );
}

/// 没有数据面时只告警丢弃，不 panic；这条路径对应单测直接构造的裸 UDP 服务。
#[tokio::test]
async fn dispatch_without_data_plane_is_dropped() {
    let message = channel_message(2530, b"body");
    dispatch_kcp_message(None, AGENT_ID, &message).await;
}

/// 2515：文件下载 open → write → close 三段都经 KCP 原生 FS handler 落库并广播。
///
/// 这是子项 6 的正主：agent 用 2515 通道把下载分片直接推上来，core 走与 TCP
/// 回调完全相同的 `CommandFs/Download` 状态机，进度事件依次是 Started /
/// InProgress，最后以完成回执收尾。
#[tokio::test]
async fn fs_download_over_kcp_runs_open_write_close() {
    let events = EventBus::new(16);
    let mut receiver = events.subscribe();
    let plane = test_plane(events.clone()).await;
    let file_id: u32 = 0x0BAD_F00D;
    let remote_path = r"C:\loot\kcp.bin";
    let payload_bytes = b"kcp-download-body".to_vec();

    // OPEN：subcommand=Download / mode=0 / file_id / expected_size / utf16 路径。
    let mut open = Vec::new();
    add_u32(&mut open, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut open, 0);
    add_u32(&mut open, file_id);
    open.extend_from_slice(&(payload_bytes.len() as u64).to_le_bytes());
    let mut path_bytes = Vec::new();
    for word in remote_path.encode_utf16() {
        path_bytes.extend_from_slice(&word.to_le_bytes());
    }
    add_u32(&mut open, path_bytes.len() as u32);
    open.extend_from_slice(&path_bytes);
    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message(2515, &open)).await;

    // WRITE：subcommand / mode=1 / file_id / chunk（u32 长度 + 字节）。
    let mut write = Vec::new();
    add_u32(&mut write, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut write, 1);
    add_u32(&mut write, file_id);
    add_u32(&mut write, payload_bytes.len() as u32);
    write.extend_from_slice(&payload_bytes);
    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message(2515, &write)).await;

    // CLOSE：subcommand / mode=2 / file_id / reason=0（正常结束）。
    let mut close = Vec::new();
    add_u32(&mut close, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut close, 2);
    add_u32(&mut close, file_id);
    add_u32(&mut close, 0);
    dispatch_kcp_message(Some(&plane), AGENT_ID, &channel_message(2515, &close)).await;

    let mut states = Vec::new();
    let mut finished = false;
    while let Ok(Some(event)) = tokio::time::timeout(NO_EVENT_WINDOW, receiver.recv()).await {
        let OperatorMessage::AgentResponse(message) = event else {
            continue;
        };
        if let Some(state) = message.info.extra.get("State").and_then(|value| value.as_str()) {
            states.push(state.to_owned());
        }
        // 完成回执的定位文本写在 extra["Message"]，output 列是空的。
        if let Some(text) = message.info.extra.get("Message").and_then(|value| value.as_str()) {
            if text.contains("Finished download of file") {
                finished = true;
                break;
            }
        }
        if states.len() > 8 {
            break;
        }
    }

    assert_eq!(
        states,
        vec!["Started".to_owned(), "InProgress".to_owned()],
        "KCP 2515 应依次广播 Started / InProgress；实际：{states:?}"
    );
    assert!(finished, "close(reason=0) 应广播完成回执");
    assert_eq!(plane.downloads.buffered_bytes().await, 0, "完成后活动下载表应清空");
    assert!(plane.downloads.active_for_agent(AGENT_ID).await.is_empty(), "完成后不应残留活动下载");
}
