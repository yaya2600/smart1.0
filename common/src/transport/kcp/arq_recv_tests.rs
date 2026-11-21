//! `arq_recv.rs` 的单测：顺序接收、乱序缓存、去重、消息重组与窗口通告。

use super::KCP_MSS_BYTES;
use super::arq::KcpSender;
use super::arq_recv::{KcpRecvBuffer, KcpRecvOutcome};
use super::segment::{KcpCommand, KcpSegment};

/// 造一个数据段，conv 固定 7，时间戳与窗口字段填 0。
fn push_seg(sn: u32, frg: u8) -> KcpSegment {
    KcpSegment { conv: 7, cmd: KcpCommand::Push, frg, wnd: 0, ts: 0, sn, una: 0 }
}

#[test]
fn in_order_segment_advances_rcv_nxt_and_recv_returns_payload() {
    let mut recv = KcpRecvBuffer::new(7);
    let outcome = recv.input(&push_seg(0, 0), b"hello");

    assert_eq!(outcome, KcpRecvOutcome::InOrder);
    assert_eq!(recv.rcv_nxt, 1);
    assert_eq!(recv.recv(), Some(b"hello".to_vec()));
    assert_eq!(recv.rcv_nxt, 1);
    assert!(recv.buf.is_empty());
}

#[test]
fn out_of_order_segment_waits_in_buffer() {
    let mut recv = KcpRecvBuffer::new(7);
    let outcome = recv.input(&push_seg(2, 0), b"later");

    assert_eq!(outcome, KcpRecvOutcome::OutOfOrder);
    assert_eq!(recv.rcv_nxt, 0);
    assert_eq!(recv.buf.len(), 1);
    assert_eq!(recv.recv(), None);
}

#[test]
fn filling_gap_advances_rcv_nxt_past_buffered_tail() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.input(&push_seg(1, 0), b"one");
    recv.input(&push_seg(2, 0), b"two");
    let outcome = recv.input(&push_seg(0, 0), b"zero");

    assert_eq!(outcome, KcpRecvOutcome::InOrder);
    assert_eq!(recv.rcv_nxt, 3);
    assert_eq!(recv.recv(), Some(b"zero".to_vec()));
    assert_eq!(recv.recv(), Some(b"one".to_vec()));
    assert_eq!(recv.recv(), Some(b"two".to_vec()));
    assert_eq!(recv.recv(), None);
}

#[test]
fn duplicate_below_rcv_nxt_is_dropped() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.input(&push_seg(0, 0), b"a");
    assert_eq!(recv.recv(), Some(b"a".to_vec()));

    assert_eq!(recv.input(&push_seg(0, 0), b"a"), KcpRecvOutcome::Duplicate);
    assert!(recv.buf.is_empty());
}

#[test]
fn duplicate_inside_buffer_is_dropped() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.input(&push_seg(1, 0), b"one");

    assert_eq!(recv.input(&push_seg(1, 0), b"other"), KcpRecvOutcome::Duplicate);
    assert_eq!(recv.buf.len(), 1);
    assert_eq!(recv.buf[0].payload, b"one".to_vec());
}

#[test]
fn segment_beyond_window_is_rejected() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.window = 4;

    // 距离 4 已经等于窗口，缓存不下；距离 3 仍在窗口内。
    assert_eq!(recv.input(&push_seg(4, 0), b"far"), KcpRecvOutcome::OutOfWindow);
    assert_eq!(recv.input(&push_seg(3, 0), b"near"), KcpRecvOutcome::OutOfOrder);
    assert_eq!(recv.buf.len(), 1);
}

#[test]
fn multi_fragment_message_is_reassembled_in_order() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.input(&push_seg(0, 2), b"AA");
    recv.input(&push_seg(1, 1), b"BB");
    // 前两段还没到齐，不能提前交出半条消息。
    assert_eq!(recv.recv(), None);

    recv.input(&push_seg(2, 0), b"CC");
    assert_eq!(recv.recv(), Some(b"AABBCC".to_vec()));
    assert!(recv.buf.is_empty());
}

#[test]
fn incomplete_multi_fragment_message_returns_none() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.input(&push_seg(0, 2), b"AA");
    recv.input(&push_seg(1, 1), b"BB");

    assert_eq!(recv.rcv_nxt, 2);
    assert_eq!(recv.recv(), None);
    assert_eq!(recv.buf.len(), 2);
}

#[test]
fn mid_message_head_is_not_reassembled_into_truncated_message() {
    let mut recv = KcpRecvBuffer::new(7);
    // 首段丢了，只有后半段：队头序号 1 不是新消息起点，绝不能拼成一条短消息。
    recv.input(&push_seg(1, 1), b"BB");
    recv.input(&push_seg(2, 0), b"CC");

    assert_eq!(recv.recv(), None);
    // 首段补到以后仍然能拼回完整消息。
    recv.input(&push_seg(0, 2), b"AA");
    assert_eq!(recv.recv(), Some(b"AABBCC".to_vec()));
}

#[test]
fn recv_wnd_shrinks_with_buffered_segments() {
    let mut recv = KcpRecvBuffer::new(7);
    assert_eq!(recv.recv_wnd(), 128);

    recv.input(&push_seg(1, 0), b"one");
    recv.input(&push_seg(0, 0), b"zero");
    assert_eq!(recv.recv_wnd(), 126);

    assert_eq!(recv.recv(), Some(b"zero".to_vec()));
    assert_eq!(recv.recv(), Some(b"one".to_vec()));
    assert_eq!(recv.recv_wnd(), 128);
}

#[test]
fn ack_segment_reports_last_contiguous_sn_and_window() {
    let mut recv = KcpRecvBuffer::new(7);
    recv.input(&push_seg(0, 0), b"a");
    recv.input(&push_seg(1, 0), b"b");

    let ack = recv.build_ack(9, 120);
    assert_eq!(ack.conv, 7);
    assert_eq!(ack.cmd, KcpCommand::Ack);
    assert_eq!(ack.sn, 1);
    assert_eq!(ack.una, 9);
    assert_eq!(ack.wnd, 126);
    assert_eq!(ack.ts, 120);
}

#[test]
fn ack_on_empty_buffer_clamps_sn_to_zero() {
    let recv = KcpRecvBuffer::new(7);
    let ack = recv.build_ack(0, 5);

    assert_eq!(ack.sn, 0);
    assert_eq!(ack.wnd, 128);
}

#[test]
fn non_push_command_is_ignored() {
    let mut recv = KcpRecvBuffer::new(7);
    let ack = recv.build_ack(0, 0);

    assert_eq!(recv.input(&ack, &[]), KcpRecvOutcome::Ignored);
    assert_eq!(recv.rcv_nxt, 0);
}

#[test]
fn sender_output_round_trips_through_receiver() {
    let mut sender = KcpSender::new(7);
    let message = vec![0x5Au8; KCP_MSS_BYTES * 2 + 17];
    assert_eq!(sender.push_payload(&message, 0), message.len());

    let mut recv = KcpRecvBuffer::new(7);
    for outbound in sender.update(0) {
        recv.input(&outbound.segment, &outbound.payload);
    }
    assert_eq!(recv.rcv_nxt, 3);
    assert_eq!(recv.recv(), Some(message));
}
