//! [`KcpSession`] 装配层单测：入队切段、数据报分发、ACK 回路与窗口同步。

use super::super::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_SCREEN};
use super::segment::{KCP_SEGMENT_HEADER_LEN, KcpCommand, KcpSegment};
use super::session::KcpSession;
use super::{KCP_MSS_BYTES, KCP_MTU_BYTES, derive_conv};

/// 把一段测试数据填成可区分的内容，便于逐字节对拍。
fn sample_bytes(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from(index % 251).expect("模 251 的余数必然落在 u8 范围"))
        .collect()
}

/// 解析一个出站数据报：校验通道标识后返回段头与载荷。
fn parse_datagram(bytes: &[u8]) -> (KcpSegment, Vec<u8>) {
    assert_eq!(bytes[0], TRANSPORT_LANE_KCP, "出站数据报必须带 KCP 通道标识");
    let (segment, payload) = KcpSegment::decode(&bytes[1..]).expect("出站数据报必须能解码");
    (segment, payload.to_vec())
}

/// 造一个只有段头的数据报（ACK / 窗口类命令都走这条路）。
fn header_only(segment: &KcpSegment) -> Vec<u8> {
    let mut bytes = vec![TRANSPORT_LANE_KCP];
    segment.encode(&[], &mut bytes).expect("空载荷段必须能编码");
    bytes
}

#[test]
fn send_splits_into_mss_chunks_and_tags_each_datagram() {
    let mut session = KcpSession::new(7);
    let data = sample_bytes(2 * KCP_MSS_BYTES + 17);

    assert_eq!(session.send(&data, 0), data.len());
    let datagrams = session.tick(0);
    assert_eq!(datagrams.len(), 3);

    let mut joined = Vec::new();
    let mut fragments = Vec::new();
    for datagram in &datagrams {
        assert!(datagram.len() <= KCP_MTU_BYTES, "单包不得超过 MTU");
        let (segment, payload) = parse_datagram(datagram);
        assert_eq!(segment.cmd, KcpCommand::Push);
        assert_eq!(segment.conv, 7);
        fragments.push(segment.frg);
        joined.extend_from_slice(&payload);
    }

    // 一次写入的三段：frg 从「片数 - 1」递减到 0，拼回来必须与原数据一致。
    assert_eq!(fragments, vec![2, 1, 0]);
    assert_eq!(joined, data);
}

#[test]
fn send_reports_only_accepted_bytes_when_window_is_full() {
    let mut session = KcpSession::new(1);
    let oversized = vec![0u8; KCP_MSS_BYTES * 130];

    let accepted = session.send(&oversized, 0);
    assert_eq!(accepted, KCP_MSS_BYTES * 128, "窗口 128 段只收 128 段");
    assert_eq!(session.send(&oversized, 0), 0, "窗口满后不再接受新数据");
    assert_eq!(session.available_window(), 0);
}

#[test]
fn roundtrip_reassembles_message_and_ack_unblocks_sender() {
    let mut sender = KcpSession::new(42);
    let mut receiver = KcpSession::new(42);
    let data = sample_bytes(2 * KCP_MSS_BYTES + 17);

    sender.send(&data, 0);
    let mut acks = Vec::new();
    for datagram in sender.tick(0) {
        acks.extend(receiver.on_datagram(&datagram, 5));
    }
    assert_eq!(acks.len(), 3, "每个 Push 段都要回一条 ACK");
    assert_eq!(receiver.recv(), Some(data));
    assert_eq!(receiver.recv(), None, "一条消息只应交付一次");

    for datagram in acks {
        sender.on_datagram(&datagram, 10);
    }
    assert_eq!(sender.sender.snd_una, 3, "三条 ACK 应把确认点推到 3");
    assert!(sender.tick(20).is_empty(), "全部确认后不应再有待发段");
}

#[test]
fn wrong_lane_tag_is_dropped_without_state_change() {
    let mut sender = KcpSession::new(9);
    let mut receiver = KcpSession::new(9);
    sender.send(&sample_bytes(KCP_MSS_BYTES), 0);
    let mut datagram = sender.tick(0).remove(0);

    datagram[0] = TRANSPORT_LANE_SCREEN;
    assert!(receiver.on_datagram(&datagram, 0).is_empty());
    assert_eq!(receiver.receiver.rcv_nxt, 0, "屏幕 lane 的字节不能进 KCP");
}

#[test]
fn wrong_conv_is_dropped() {
    let mut sender = KcpSession::new(1);
    let mut receiver = KcpSession::new(2);
    sender.send(&sample_bytes(KCP_MSS_BYTES), 0);

    let datagram = sender.tick(0).remove(0);
    assert!(receiver.on_datagram(&datagram, 0).is_empty());
    assert_eq!(receiver.receiver.rcv_nxt, 0);
}

#[test]
fn malformed_datagrams_are_dropped_without_panic() {
    let mut session = KcpSession::new(3);

    // 只有标识；标识 + 半个段头；段头完整但命令字未定义。
    assert!(session.on_datagram(&[TRANSPORT_LANE_KCP], 0).is_empty());
    assert!(session.on_datagram(&[TRANSPORT_LANE_KCP, 0x51, 0x00], 0).is_empty());

    let mut bad_header = vec![TRANSPORT_LANE_KCP];
    bad_header.extend_from_slice(&[0u8; KCP_SEGMENT_HEADER_LEN]);
    bad_header[1 + 4] = 0x99;
    assert!(session.on_datagram(&bad_header, 0).is_empty());

    // 声明载荷超过实际字节数。
    let mut truncated = vec![TRANSPORT_LANE_KCP];
    truncated.extend_from_slice(&[0u8; KCP_SEGMENT_HEADER_LEN]);
    truncated[1 + 4] = KcpCommand::Push.to_wire();
    truncated[1 + 20..1 + 24].copy_from_slice(&32u32.to_le_bytes());
    assert!(session.on_datagram(&truncated, 0).is_empty());
}

#[test]
fn single_push_yields_ack_carrying_current_window() {
    let mut sender = KcpSession::new(5);
    let mut receiver = KcpSession::new(5);
    sender.send(&sample_bytes(KCP_MSS_BYTES), 0);

    let replies = receiver.on_datagram(&sender.tick(0).remove(0), 7);
    assert_eq!(replies.len(), 1, "一个数据报最多回一条 ACK");
    let (ack, payload) = parse_datagram(&replies[0]);
    assert_eq!(ack.cmd, KcpCommand::Ack);
    assert!(payload.is_empty());
    assert_eq!(ack.conv, 5);
    assert_eq!(ack.sn, 0, "确认到第 0 段");
    assert_eq!(ack.wnd, 127, "收下 1 段后还剩 127 段容量");
}

#[test]
fn batched_pushes_return_one_ack_for_last_contiguous_segment() {
    let mut sender = KcpSession::new(11);
    let mut receiver = KcpSession::new(11);
    sender.send(&vec![0u8; 3 * KCP_MSS_BYTES], 0);

    let datagrams = sender.tick(0);
    assert_eq!(datagrams.len(), 3);
    let mut last_ack = None;
    for datagram in datagrams {
        let replies = receiver.on_datagram(&datagram, 3);
        assert_eq!(replies.len(), 1);
        last_ack = Some(parse_datagram(&replies[0]).0);
    }

    let ack = last_ack.expect("至少有一条 ACK");
    assert_eq!(ack.sn, 2, "累计确认应推到最后一个连续段");
    assert_eq!(ack.wnd, 125, "收下 3 段后还剩 125 段容量");
}

#[test]
fn window_ask_is_answered_with_window_size() {
    let mut sender = KcpSession::new(13);
    let mut receiver = KcpSession::new(13);
    sender.send(&vec![0u8; 3 * KCP_MSS_BYTES], 0);
    for datagram in sender.tick(0) {
        receiver.on_datagram(&datagram, 1);
    }

    let ask =
        KcpSegment { conv: 13, cmd: KcpCommand::WindowAsk, frg: 0, wnd: 0, ts: 2, sn: 0, una: 0 };
    let replies = receiver.on_datagram(&header_only(&ask), 2);
    assert_eq!(replies.len(), 1);
    let (size, payload) = parse_datagram(&replies[0]);
    assert_eq!(size.cmd, KcpCommand::WindowSize);
    assert!(payload.is_empty());
    assert_eq!(size.wnd, 125, "窗口通告必须反映真实剩余容量");
    assert_eq!(size.ts, 2);
}

#[test]
fn tick_syncs_local_receive_window_from_buffer() {
    let mut sender = KcpSession::new(17);
    let mut receiver = KcpSession::new(17);
    sender.send(&vec![0u8; 5 * KCP_MSS_BYTES], 0);
    for datagram in sender.tick(0) {
        receiver.on_datagram(&datagram, 1);
    }

    assert_eq!(receiver.sender.local_rcv_wnd, 128, "未 tick 前仍是初值");
    receiver.tick(1);
    assert_eq!(receiver.sender.local_rcv_wnd, 123, "tick 必须同步真实剩余容量");
}

#[test]
fn recv_refreshes_window_after_message_is_taken() {
    let mut sender = KcpSession::new(19);
    let mut receiver = KcpSession::new(19);
    let data = vec![0u8; 2 * KCP_MSS_BYTES];
    sender.send(&data, 0);
    for datagram in sender.tick(0) {
        receiver.on_datagram(&datagram, 1);
    }

    assert_eq!(receiver.receiver.recv_wnd(), 126);
    assert_eq!(receiver.recv(), Some(data));
    assert_eq!(receiver.receiver.recv_wnd(), 128, "取走消息后容量应归还");
    assert_eq!(receiver.sender.local_rcv_wnd, 128, "取走消息后应立刻同步给发送侧");
}

#[test]
fn conv_follows_session_id() {
    let first = KcpSession::from_session_id(b"session-a");
    let second = KcpSession::from_session_id(b"session-a");
    let other = KcpSession::from_session_id(b"session-b");

    assert_eq!(first.conv(), derive_conv(b"session-a"));
    assert_eq!(first.conv(), second.conv());
    assert_ne!(first.conv(), other.conv());
}
