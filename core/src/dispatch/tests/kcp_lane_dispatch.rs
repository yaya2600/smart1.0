//! KCP lane 通道消息派发用例。
//!
//! 这里验证两件事：通道头拆解只认 2530 / 2560 / 2600 三个已登记通道；
//! 拆出的正文被原样交给原生 handler，落库与广播结果与 TCP 回调路径一致。
//! 用例不经过真实 UDP socket，直接调 `dispatch_kcp_message`。

use std::time::Duration;

use red_cell_common::demon::DemonTransferCommand;
use red_cell_common::operator::OperatorMessage;

use super::super::{DownloadState, DownloadTracker};
use super::common::add_u32;
use crate::EventBus;
use crate::screen_udp::KcpDataPlane;
use crate::screen_udp_kcp_dispatch::{
    KcpChannelMessageError, dispatch_kcp_message, split_kcp_channel_message,
};

/// 测试用 agent 标识。
const AGENT_ID: u32 = 0x0000_2530;

/// 链路层固定填的 request_id：KCP 通道头没有这个字段。
const KCP_REQUEST_ID: u32 = 0;

/// 「没有广播」的观察窗口：40 ms 足够 handler 全部同步逻辑跑完。
const NO_EVENT_WINDOW: Duration = Duration::from_millis(40);

/// 拼一条 KCP 通道消息：u32 小端通道号 + 原生回调体。
fn channel_message(channel: u32, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    add_u32(&mut message, channel);
    message.extend_from_slice(body);
    message
}

/// 通道头拆解：合法通道放行，短包与未知通道各自报错。
#[test]
fn split_kcp_channel_message_rejects_short_and_unknown() {
    let message = channel_message(2530, b"body");
    let (channel, payload) =
        split_kcp_channel_message(&message).expect("2530 是已登记通道，应拆头成功");
    assert_eq!(channel, 2530);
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
}

/// 未知通道即使有数据面也不得广播任何事件。
#[tokio::test]
async fn unknown_channel_is_dropped_without_event() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let downloads = DownloadTracker::new(1024 * 1024);
    let plane = KcpDataPlane { events: events.clone(), downloads };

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
    let downloads = DownloadTracker::new(1024 * 1024);
    let file_id: u32 = 0xABCD_EF01;

    downloads
        .start(
            AGENT_ID,
            file_id,
            DownloadState {
                request_id: 77,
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

    let plane = KcpDataPlane { events: events.clone(), downloads };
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

/// 2560：KCP 完整消息按原生 memfile 回执落事件。
#[tokio::test]
async fn memfile_over_kcp_broadcasts_registration_result() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let downloads = DownloadTracker::new(1024 * 1024);
    let plane = KcpDataPlane { events: events.clone(), downloads };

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
    let downloads = DownloadTracker::new(1024 * 1024);
    let plane = KcpDataPlane { events: events.clone(), downloads };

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
