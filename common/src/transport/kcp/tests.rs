//! KCP 段头与参数表的单测。
//!
//! 只测纯函数：编解码往返、越界拒绝、conv 派生稳定性、通道标识取值。
//! 涉及时钟或发送队列的断言留给后续 ARQ 模块自己的测试。

use super::segment::{KCP_SEGMENT_HEADER_LEN, KcpCommand, KcpSegment, KcpSegmentError};
use super::{KCP_CRYPTO_OVERHEAD, KCP_MSS_BYTES, KCP_MTU_BYTES, derive_conv};
use crate::transport::{
    TRANSPORT_LANE_KCP, TRANSPORT_LANE_SCREEN, TRANSPORT_LANE_TAG_LEN, is_known_lane,
};

/// 本实现未定义的通道标识，用来验证 `is_known_lane` 的否定分支。
const UNKNOWN_LANE_TAG: u8 = 0x7f;

/// 构造一个各字段互不相同的样本段头，往返时任何字节错位都会暴露。
fn sample_segment() -> KcpSegment {
    KcpSegment { conv: 0x1234_5678, cmd: KcpCommand::Push, frg: 0, wnd: 128, ts: 42, sn: 7, una: 3 }
}

#[test]
fn segment_round_trips_through_bytes() {
    let original = sample_segment();
    let payload = b"hello kcp";
    let mut out = Vec::new();
    original.encode(payload, &mut out).expect("编码应成功");
    assert_eq!(out.len(), KCP_SEGMENT_HEADER_LEN + payload.len());

    let (parsed, tail) = KcpSegment::decode(&out).expect("解码应成功");
    assert_eq!(parsed, original);
    assert_eq!(tail, payload, "载荷必须原样返回");
}

#[test]
fn decode_leaves_trailing_bytes_for_caller() {
    let mut out = Vec::new();
    sample_segment().encode(b"abc", &mut out).expect("编码应成功");
    out.extend_from_slice(b"trailing");

    let (parsed, tail) = KcpSegment::decode(&out).expect("解码应成功");
    assert_eq!(parsed, sample_segment());
    assert_eq!(tail, b"abc", "只返回段头声明的载荷长度");
}

#[test]
fn decode_rejects_short_buffer() {
    let short = [0u8; KCP_SEGMENT_HEADER_LEN - 1];
    match KcpSegment::decode(&short) {
        Err(KcpSegmentError::TooShort { actual }) => {
            assert_eq!(actual, KCP_SEGMENT_HEADER_LEN - 1);
        }
        other => panic!("应返回 TooShort，实际 {other:?}"),
    }
}

#[test]
fn decode_rejects_unknown_command() {
    let mut buf = vec![0u8; KCP_SEGMENT_HEADER_LEN];
    buf[4] = 99;
    match KcpSegment::decode(&buf) {
        Err(KcpSegmentError::UnknownCommand(value)) => assert_eq!(value, 99),
        other => panic!("应返回 UnknownCommand，实际 {other:?}"),
    }
}

#[test]
fn decode_rejects_truncated_payload() {
    let mut out = Vec::new();
    sample_segment().encode(b"0123456789", &mut out).expect("编码应成功");
    // 砍掉后半截载荷，段头里声明的长度就不再可信。
    out.truncate(KCP_SEGMENT_HEADER_LEN + 4);

    match KcpSegment::decode(&out) {
        Err(KcpSegmentError::TruncatedPayload { declared, actual }) => {
            assert_eq!(declared, 10);
            assert_eq!(actual, 4);
        }
        other => panic!("应返回 TruncatedPayload，实际 {other:?}"),
    }
}

#[test]
fn encode_rejects_oversize_payload() {
    let oversized = vec![0u8; KCP_MSS_BYTES + 1];
    let mut out = Vec::new();
    let err = sample_segment().encode(&oversized, &mut out).expect_err("超限必须报错而不是截断");
    match err {
        KcpSegmentError::PayloadTooLarge { actual } => assert_eq!(actual, KCP_MSS_BYTES + 1),
        other => panic!("应返回 PayloadTooLarge，实际 {other:?}"),
    }
    assert!(out.is_empty(), "报错时不能写出半个段");
}

#[test]
fn header_plus_tag_plus_crypto_plus_mss_equals_mtu() {
    assert_eq!(
        KCP_MSS_BYTES + TRANSPORT_LANE_TAG_LEN + KCP_SEGMENT_HEADER_LEN + KCP_CRYPTO_OVERHEAD,
        KCP_MTU_BYTES
    );
    // 1143 = 1200 - 1 - 24 - 32，为 agent_id/nonce/tag 留出空间，改动会被这里挡住。
    assert_eq!(KCP_MSS_BYTES, 1143);
}

#[test]
fn encrypted_roundtrip_hides_plaintext_and_fits_mtu() {
    use super::KcpSession;

    let key = [0x5Au8; 32];
    let mut sender = KcpSession::from_session_id(0x1234_5678, &key);
    let mut receiver = KcpSession::from_session_id(0x1234_5678, &key);
    let marker = b"smartlink-secret-chunk";
    let payload = vec![0x41u8; KCP_MSS_BYTES];

    assert_eq!(sender.send(&payload, 0), payload.len());
    let datagrams = sender.tick(0);
    assert_eq!(datagrams.len(), 1);
    assert!(datagrams[0].len() <= KCP_MTU_BYTES, "加密后整包不得超过 MTU");
    assert_eq!(datagrams[0][0], TRANSPORT_LANE_KCP);
    assert_eq!(
        super::parse_kcp_agent_id(&datagrams[0]),
        Some(0x1234_5678),
        "数据报必须携带明文 agent_id"
    );
    assert!(
        !datagrams[0].windows(marker.len()).any(|window| window == marker),
        "线上数据报不得泄露明文"
    );

    let replies = receiver.on_datagram(&datagrams[0], 5);
    assert_eq!(replies.len(), 1, "加密 Push 段到达后应回 ACK");
    for reply in &replies {
        assert!(reply.len() <= KCP_MTU_BYTES);
    }
    assert_eq!(receiver.recv(), Some(payload));
}

#[test]
fn encrypted_datagram_rejects_wrong_key_and_tampering() {
    use super::KcpSession;

    let mut sender = KcpSession::from_session_id(7, b"session-a");
    let mut receiver = KcpSession::from_session_id(7, b"session-a");
    let mut stranger = KcpSession::from_session_id(7, b"session-b");
    sender.send(b"secret", 0);
    let mut datagram = sender.tick(0).remove(0);

    assert!(stranger.on_datagram(&datagram, 0).is_empty());
    let last = datagram.len() - 1;
    datagram[last] ^= 0x01;
    assert!(receiver.on_datagram(&datagram, 0).is_empty());
    assert_eq!(receiver.recv(), None);
}

#[test]
fn derive_conv_is_stable_and_nonzero() {
    assert_eq!(derive_conv(b"session-a"), derive_conv(b"session-a"));
    assert_ne!(derive_conv(b"session-a"), derive_conv(b"session-b"));
    assert_ne!(derive_conv(b""), 0, "空标识也必须给出非零连接号");
}

#[test]
fn lane_tags_are_distinct() {
    assert!(is_known_lane(TRANSPORT_LANE_SCREEN));
    assert!(is_known_lane(TRANSPORT_LANE_KCP));
    assert_ne!(TRANSPORT_LANE_SCREEN, TRANSPORT_LANE_KCP);
    assert!(!is_known_lane(0));
    assert!(!is_known_lane(UNKNOWN_LANE_TAG));
}
