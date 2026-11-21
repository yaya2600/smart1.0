//! `arq_flush.rs` 的单测：ACK 推进、快速重传、超时退避、每 tick 上限。

use super::KCP_MSS_BYTES;
use super::KCP_RCV_WND;
use super::arq::{KCP_RTO_MAX_MS, KcpSendState, KcpSender};
use super::arq_flush::{KCP_MAX_SEGMENTS_PER_TICK, KCP_RTO_BACKOFF_MULT};
use super::segment::KcpCommand;

/// 造一个装了 `count` 段（每段满 MSS）的发送队列，conv 固定 7。
fn sender_with(count: usize) -> KcpSender {
    let mut sender = KcpSender::new(7);
    let bytes = vec![0xABu8; KCP_MSS_BYTES * count];
    let accepted = sender.push_payload(&bytes, 0);
    assert_eq!(accepted, KCP_MSS_BYTES * count);
    sender
}

#[test]
fn update_sends_window_segments_and_advances_snd_nxt() {
    let mut sender = sender_with(3);
    let out = sender.update(0);

    assert_eq!(out.len(), 3);
    assert_eq!(sender.snd_nxt, 3);
    assert_eq!(out[0].segment.conv, 7);
    assert_eq!(out[0].segment.cmd, KcpCommand::Push);
    assert_eq!(out[0].segment.wnd, KCP_RCV_WND);
    assert_eq!(out[0].segment.sn, 0);
    assert_eq!(out[0].payload.len(), KCP_MSS_BYTES);
    // 三段一次写入，frg 从 2 递减到 0。
    assert_eq!(out[0].segment.frg, 2);
    assert_eq!(out[2].segment.frg, 0);
    assert!(sender.buf.iter().all(|entry| entry.state == KcpSendState::Sent));
    assert!(sender.buf.iter().all(|entry| entry.xmit == 1));
}

#[test]
fn update_holds_segments_outside_window() {
    let mut sender = sender_with(3);
    sender.window = 2;
    let out = sender.update(0);

    assert_eq!(out.len(), 2);
    assert_eq!(sender.snd_nxt, 2);
    assert_eq!(sender.buf[2].state, KcpSendState::Queued);
}

#[test]
fn ack_marks_entries_and_reclaims_head() {
    let mut sender = sender_with(3);
    sender.update(0);

    sender.input_ack(1, 15);

    assert_eq!(sender.snd_una, 2);
    assert_eq!(sender.buf.len(), 1);
    assert_eq!(sender.buf[0].sn, 2);
    assert!(sender.rto.srtt > 0);
}

#[test]
fn ack_beyond_next_sn_is_clamped() {
    let mut sender = sender_with(1);
    sender.update(0);

    sender.input_ack(99, 10);

    assert_eq!(sender.snd_una, 1);
    assert!(sender.buf.is_empty());
}

#[test]
fn stale_ack_is_ignored() {
    let mut sender = sender_with(3);
    sender.update(0);
    sender.input_ack(2, 10);
    assert!(sender.buf.is_empty());

    sender.input_ack(1, 20);

    assert_eq!(sender.snd_una, 3);
}

#[test]
fn gap_stays_in_queue_after_out_of_order_ack() {
    let mut sender = sender_with(3);
    sender.update(0);

    sender.input_ack(0, 10);

    assert_eq!(sender.snd_una, 1);
    assert_eq!(sender.buf.len(), 2);
    assert_eq!(sender.buf[0].sn, 1);
    assert_eq!(sender.buf[0].state, KcpSendState::Sent);
}

#[test]
fn repeated_skips_trigger_fast_retransmit() {
    let mut sender = sender_with(4);
    sender.update(0);

    sender.input_ack(1, 5);
    sender.input_ack(2, 9);

    assert_eq!(sender.buf.len(), 1);
    assert_eq!(sender.buf[0].sn, 3);
    assert_eq!(sender.buf[0].state, KcpSendState::Lost);
}

#[test]
fn lost_segment_is_resent_before_new_segments() {
    let mut sender = sender_with(4);
    sender.update(0);
    sender.input_ack(1, 5);
    sender.input_ack(2, 9);

    let more = vec![0xCDu8; KCP_MSS_BYTES * 2];
    sender.push_payload(&more, 9);
    let out = sender.update(9);

    assert_eq!(out[0].segment.sn, 3);
    assert_eq!(out[1].segment.sn, 4);
    assert_eq!(out[1].segment.cmd, KcpCommand::Push);
}

#[test]
fn timeout_retransmits_and_backs_off() {
    let mut sender = sender_with(1);
    sender.update(0);
    let initial_rto = sender.buf[0].rto;
    assert_eq!(initial_rto, sender.rto.rto);

    assert!(sender.update(initial_rto - 1).is_empty());
    let out = sender.update(initial_rto);

    assert_eq!(out.len(), 1);
    assert_eq!(sender.buf[0].xmit, 2);
    assert_eq!(sender.buf[0].rto, initial_rto.saturating_mul(KCP_RTO_BACKOFF_MULT));
}

#[test]
fn rto_backoff_stops_at_max() {
    let mut sender = sender_with(1);
    sender.update(0);
    sender.buf[0].rto = KCP_RTO_MAX_MS;
    sender.buf[0].resend_ts = 0;

    sender.update(1);

    assert_eq!(sender.buf[0].rto, KCP_RTO_MAX_MS);
}

#[test]
fn per_tick_cap_splits_batch() {
    let mut sender = sender_with(128);
    let first = sender.update(0);
    assert_eq!(first.len(), KCP_MAX_SEGMENTS_PER_TICK);

    let second = sender.update(0);
    assert_eq!(second.len(), 128 - KCP_MAX_SEGMENTS_PER_TICK);
    assert_eq!(sender.snd_nxt, 128);
}

#[test]
fn rtt_sample_updates_srtt_on_first_ack() {
    let mut sender = sender_with(1);
    sender.update(0);

    sender.input_ack(0, 40);

    assert_eq!(sender.rto.srtt, 40);
    assert_eq!(sender.rto.rttvar, 20);
    assert_eq!(sender.rto.rto, 120);
}

#[test]
fn retransmitted_segment_skips_rtt_sample() {
    let mut sender = sender_with(1);
    sender.update(0);
    sender.update(300);

    sender.input_ack(0, 400);

    assert_eq!(sender.rto.srtt, 0);
}

#[test]
fn dead_link_gate_follows_rto_multiple() {
    let mut sender = sender_with(1);
    sender.update(0);
    let gate = sender.rto.dead_link_ms();

    assert!(!sender.is_dead_link(gate));
    assert!(sender.is_dead_link(gate + 1));
}
