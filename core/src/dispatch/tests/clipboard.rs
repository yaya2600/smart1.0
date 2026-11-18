//! 2610 剪切板回执的落库单测。
//!
//! 与 `kerberos_persist.rs` 同口径：直接查 `agent_responses().list_for_agent`，
//! 钉死「回执必须写进 `ts_agent_responses`」这一条不变量，避免前端刷新后丢行。

use super::super::clipboard::handle_clipboard_callback;
use crate::EventBus;
use red_cell_common::clipboard::{ClipboardResponse, encode_response};
use red_cell_common::demon::DemonCommand;

/// 测试用 agent 标识。
const AGENT_ID: u32 = 0xC0FF_EE00;

/// 测试用请求标识。
const REQUEST_ID: u32 = 7;

/// 把响应编码后交给 handler，返回落库的第一行。
async fn run_case(response: ClipboardResponse) -> crate::AgentResponseRecord {
    let events = EventBus::new(8);
    let (database, registry) = super::common::test_db_registry().await;
    super::common::seed_agent(&registry, AGENT_ID).await;
    let payload = encode_response(&response).expect("响应编码不应失败");

    let result =
        handle_clipboard_callback(&registry, &database, &events, AGENT_ID, REQUEST_ID, &payload)
            .await;
    assert!(result.is_ok(), "剪切板回执处理不应报错: {result:?}");

    let rows = database.agent_responses().list_for_agent(AGENT_ID).await.expect("读取落库回执");
    assert_eq!(rows.len(), 1, "每次回执应落库一条记录");
    rows.into_iter().next().expect("已断言恰好一行")
}

/// Get 成功：正文写进 output，kind 为 Good。
#[tokio::test]
async fn clipboard_get_success_persists_text_output() {
    let row = run_case(ClipboardResponse::ok("读到的中文内容")).await;

    assert_eq!(row.command_id, u32::from(DemonCommand::CommandClipboard));
    assert_eq!(row.request_id, REQUEST_ID);
    assert_eq!(row.response_type, "Good");
    assert_eq!(row.message, "剪切板操作成功");
    assert_eq!(row.output, "读到的中文内容");
}

/// Set 成功：文本为空（协议规定 Set 回执不携带正文）。
#[tokio::test]
async fn clipboard_set_success_persists_empty_output() {
    let row = run_case(ClipboardResponse::ok("")).await;

    assert_eq!(row.response_type, "Good");
    assert!(row.output.is_empty(), "Set 成功不应产生输出正文");
}

/// 平台不支持：kind 为 Info（不是错误），output 为空。
#[tokio::test]
async fn clipboard_unsupported_platform_persists_info() {
    let row = run_case(ClipboardResponse::unsupported_platform()).await;

    assert_eq!(row.response_type, "Info");
    assert_eq!(row.message, "当前平台不支持剪切板");
    assert!(row.output.is_empty());
}

/// 平台调用失败：kind 为 Error，agent 给的原因是 output。
#[tokio::test]
async fn clipboard_failure_persists_error_output() {
    let row = run_case(ClipboardResponse::failed("OpenClipboard 失败")).await;

    assert_eq!(row.response_type, "Error");
    assert_eq!(row.message, "剪切板操作失败");
    assert_eq!(row.output, "OpenClipboard 失败");
}

/// 坏回执（头部截断）必须报 InvalidCallbackPayload，不落库。
#[tokio::test]
async fn clipboard_truncated_callback_is_rejected() {
    let events = EventBus::new(8);
    let (database, registry) = super::common::test_db_registry().await;
    super::common::seed_agent(&registry, AGENT_ID).await;

    let result =
        handle_clipboard_callback(&registry, &database, &events, AGENT_ID, REQUEST_ID, &[0, 0])
            .await;
    assert!(result.is_err(), "截断回执应被拒绝");

    let rows = database.agent_responses().list_for_agent(AGENT_ID).await.expect("读取落库回执");
    assert!(rows.is_empty(), "坏回执不应写库");
}
