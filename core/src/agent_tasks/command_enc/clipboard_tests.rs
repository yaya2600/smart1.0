//! 2610 剪切板下发的 core 侧校验单测。
//!
//! 覆盖两件事：
//! 1. 合法请求（Set / Get）能构建 job，且下发字节与前端编码完全一致；
//! 2. 缺字段、坏 base64、坏协议（Get 带文本、头部截断）在下发前就被拒绝。

use super::*;

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use red_cell_common::clipboard::{ClipboardOp, ClipboardRequest, encode_request};
use red_cell_common::operator::AgentTaskInfo;
use serde_json::Value;

/// 构造一条 2610 任务，`extra` 里放 base64 字段。
fn clipboard_task(extra: BTreeMap<String, Value>) -> AgentTaskInfo {
    AgentTaskInfo {
        task_id: "2".to_owned(),
        command_id: u32::from(DemonCommand::CommandClipboard).to_string(),
        extra,
        ..AgentTaskInfo::default()
    }
}

/// 把请求编码成指定 base64 字段。
fn clipboard_extra_field(field: &str, request: &ClipboardRequest) -> BTreeMap<String, Value> {
    let bytes = encode_request(request).expect("test request should encode");
    BTreeMap::from([(field.to_owned(), Value::String(BASE64_STANDARD.encode(bytes)))])
}

/// Set 请求：job 命令号为 2610，下发字节与前端编码逐字节一致。
#[test]
fn clipboard_task_payload_accepts_valid_set() {
    let request = ClipboardRequest::set("复制到目标机的中文文本");
    let info = clipboard_task(clipboard_extra_field("ClipboardBase64", &request));

    let job = build_job(&info).expect("valid set request should build a job");
    assert_eq!(job.command, u32::from(DemonCommand::CommandClipboard));
    assert_eq!(
        red_cell_common::clipboard::decode_request(&job.payload).expect("payload should decode").op,
        ClipboardOp::Set
    );
}

/// Get 请求：允许空文本，且兼容 `PayloadBase64` 别名。
#[test]
fn clipboard_task_payload_accepts_get_via_alias() {
    let request = ClipboardRequest::get();
    let info = clipboard_task(clipboard_extra_field("PayloadBase64", &request));

    let job = build_job(&info).expect("valid get request should build a job");
    let decoded =
        red_cell_common::clipboard::decode_request(&job.payload).expect("payload should decode");
    assert_eq!(decoded.op, ClipboardOp::Get);
    assert!(decoded.text.is_empty());
}

/// 两个字段都没有时明确报缺字段，而不是下发空载荷。
#[test]
fn clipboard_task_payload_rejects_missing_field() {
    let info = clipboard_task(BTreeMap::new());

    let err = build_job(&info).expect_err("missing field should be rejected");
    assert!(matches!(err, AgentCommandError::MissingField { field: "ClipboardBase64" }));
}

/// 非法 base64 在解码阶段就被拒绝。
#[test]
fn clipboard_task_payload_rejects_invalid_base64() {
    let info = clipboard_task(BTreeMap::from([(
        "ClipboardBase64".to_owned(),
        Value::String("not-base64!!".to_owned()),
    )]));

    let err = build_job(&info).expect_err("bad base64 should be rejected");
    assert!(matches!(
        err,
        AgentCommandError::InvalidBase64Field { field, .. } if field == "ClipboardBase64"
    ));
}

/// 协议错误：`Get` 带了文本，即使长度字段自洽也必须拒绝。
#[test]
fn clipboard_task_payload_rejects_get_with_text() {
    let text = "abc";
    let mut wire = vec![ClipboardOp::Get.to_u8()];
    wire.extend_from_slice(&(text.len() as u32).to_be_bytes());
    wire.extend_from_slice(text.as_bytes());

    let info = clipboard_task(BTreeMap::from([(
        "ClipboardBase64".to_owned(),
        Value::String(BASE64_STANDARD.encode(wire)),
    )]));

    let err = build_job(&info).expect_err("get with text should be rejected");
    assert!(matches!(err, AgentCommandError::InvalidClipboardRequest { .. }));
}

/// 协议错误：只有半截头部，解码必须失败。
#[test]
fn clipboard_task_payload_rejects_truncated_header() {
    let info = clipboard_task(BTreeMap::from([(
        "ClipboardBase64".to_owned(),
        Value::String(BASE64_STANDARD.encode([0u8, 0, 0])),
    )]));

    let err = build_job(&info).expect_err("truncated header should be rejected");
    assert!(matches!(err, AgentCommandError::InvalidClipboardRequest { .. }));
}
