//! 2610 剪切板编解码的单测：正常往返 + 每一类拒绝路径。

use super::codec::{
    CLIPBOARD_HEADER_LEN, CLIPBOARD_MAX_BYTES, CLIPBOARD_OP_GET, CLIPBOARD_OP_SET,
    CLIPBOARD_STATUS_FAILED, CLIPBOARD_STATUS_OK, CLIPBOARD_STATUS_TOO_LARGE,
    CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM, ClipboardOp, ClipboardRequest, ClipboardResponse,
    ClipboardStatus, decode_request, decode_response, encode_request, encode_response,
};
use super::error::ClipboardError;

/// Get 请求不携带文本，往返之后 op 与空文本都保持一致。
#[test]
fn get_request_round_trips_without_text() {
    let request = ClipboardRequest::get();
    let wire = encode_request(&request).expect("get 编码不应失败");
    assert_eq!(wire.len(), CLIPBOARD_HEADER_LEN);
    assert_eq!(u32::from_be_bytes([wire[1], wire[2], wire[3], wire[4]]), 0);

    let decoded = decode_request(&wire).expect("get 解码不应失败");
    assert_eq!(decoded.op, ClipboardOp::Get);
    assert!(decoded.text.is_empty());
}

/// Set 请求带中文文本，往返之后字节与内容完全一致（UTF-8 不做任何变换）。
#[test]
fn set_request_round_trips_with_chinese_text() {
    let text = "剪切板测试：中文 + ascii + 换行\n第二行";
    let request = ClipboardRequest::set(text);
    let wire = encode_request(&request).expect("set 编码不应失败");

    let declared = u32::from_be_bytes([wire[1], wire[2], wire[3], wire[4]]) as usize;
    assert_eq!(declared, text.len());
    assert_eq!(wire[0], CLIPBOARD_OP_SET);
    assert_eq!(&wire[CLIPBOARD_HEADER_LEN..], text.as_bytes());

    let decoded = decode_request(&wire).expect("set 解码不应失败");
    assert_eq!(decoded, request);
}

/// 编码侧拒绝「Get 带文本」。
#[test]
fn encode_rejects_get_with_payload() {
    let request = ClipboardRequest { op: ClipboardOp::Get, text: "不该出现".to_owned() };
    let error = encode_request(&request).expect_err("Get 带文本必须被拒绝");
    assert!(matches!(error, ClipboardError::GetWithPayload { .. }));
}

/// 解码侧同样拒绝「Get 带文本」，即使长度字段自洽。
#[test]
fn decode_rejects_get_with_payload() {
    let text = "abc";
    let mut wire = vec![CLIPBOARD_OP_GET];
    wire.extend_from_slice(&(text.len() as u32).to_be_bytes());
    wire.extend_from_slice(text.as_bytes());

    let error = decode_request(&wire).expect_err("Get 带文本必须被拒绝");
    assert_eq!(error, ClipboardError::GetWithPayload { bytes: 3 });
}

/// 未知 op 直接报错，不做默认值兜底。
#[test]
fn decode_rejects_unknown_op() {
    let wire = [9_u8, 0, 0, 0, 0];
    let error = decode_request(&wire).expect_err("未知 op 必须被拒绝");
    assert_eq!(error, ClipboardError::UnknownOp(9));
}

/// 未知 status 直接报错。
#[test]
fn decode_rejects_unknown_status() {
    let wire = [7_u8, 0, 0, 0, 0];
    let error = decode_response(&wire).expect_err("未知 status 必须被拒绝");
    assert_eq!(error, ClipboardError::UnknownStatus(7));
}

/// 长度字段与实际剩余字节数不一致时拒绝，避免把下一条消息吃进文本。
#[test]
fn decode_rejects_length_mismatch() {
    let wire = [CLIPBOARD_OP_SET, 0, 0, 0, 5, b'a', b'b'];
    let error = decode_request(&wire).expect_err("长度不符必须被拒绝");
    assert_eq!(error, ClipboardError::LengthMismatch { declared: 5, actual: 2 });
}

/// 连固定头都不够时给出 TooShort，而不是越界读。
#[test]
fn decode_rejects_truncated_header() {
    let error = decode_request(&[CLIPBOARD_OP_GET, 0, 0]).expect_err("头部截断必须被拒绝");
    assert_eq!(error, ClipboardError::TooShort { needed: 5, actual: 3 });
}

/// 编码侧拒绝超过 256 KiB 的文本。
#[test]
fn encode_rejects_text_over_limit() {
    let text = "a".repeat(CLIPBOARD_MAX_BYTES + 1);
    let error = encode_request(&ClipboardRequest::set(text)).expect_err("超限必须被拒绝");
    assert_eq!(
        error,
        ClipboardError::TooLarge { len: CLIPBOARD_MAX_BYTES + 1, max: CLIPBOARD_MAX_BYTES }
    );
}

/// 解码侧也不相信长度字段：声明超过 256 KiB 立即拒绝，不分配大缓冲。
#[test]
fn decode_rejects_declared_length_over_limit() {
    let declared = (CLIPBOARD_MAX_BYTES + 1) as u32;
    let mut wire = vec![CLIPBOARD_STATUS_OK];
    wire.extend_from_slice(&declared.to_be_bytes());
    let error = decode_response(&wire).expect_err("超限必须被拒绝");
    assert_eq!(
        error,
        ClipboardError::TooLarge { len: CLIPBOARD_MAX_BYTES + 1, max: CLIPBOARD_MAX_BYTES }
    );
}

/// 文本不是合法 UTF-8 时拒绝，不做 lossy 替换。
#[test]
fn decode_rejects_invalid_utf8() {
    let wire = [CLIPBOARD_STATUS_FAILED, 0, 0, 0, 2, 0xFF, 0xFE];
    let error = decode_response(&wire).expect_err("非法 UTF-8 必须被拒绝");
    assert!(matches!(error, ClipboardError::InvalidUtf8 { .. }));
}

/// 四种响应状态常量与枚举双向一致。
#[test]
fn response_status_codes_round_trip() {
    let pairs = [
        (ClipboardStatus::Ok, CLIPBOARD_STATUS_OK),
        (ClipboardStatus::UnsupportedPlatform, CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM),
        (ClipboardStatus::TooLarge, CLIPBOARD_STATUS_TOO_LARGE),
        (ClipboardStatus::Failed, CLIPBOARD_STATUS_FAILED),
    ];
    for (status, raw) in pairs {
        assert_eq!(status.to_u8(), raw);
        assert_eq!(ClipboardStatus::try_from(raw).expect("状态码应可解析"), status);
    }
}

/// 成功响应带回文本；平台不支持响应文本为空。
#[test]
fn response_constructors_and_round_trip() {
    let ok = ClipboardResponse::ok("读到的内容");
    let wire = encode_response(&ok).expect("响应编码不应失败");
    assert_eq!(decode_response(&wire).expect("响应解码不应失败"), ok);

    let unsupported = ClipboardResponse::unsupported_platform();
    assert_eq!(unsupported.status, ClipboardStatus::UnsupportedPlatform);
    assert!(unsupported.text.is_empty());

    let too_large = ClipboardResponse::too_large();
    assert_eq!(too_large.status, ClipboardStatus::TooLarge);

    let failed = ClipboardResponse::failed("OpenClipboard 失败");
    assert_eq!(failed.status, ClipboardStatus::Failed);
    assert_eq!(failed.text, "OpenClipboard 失败");
}
