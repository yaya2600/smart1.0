//! `arq_window.rs` 的单测：对端窗口闸门、段头窗口回填、窗口探测节流。

use super::KCP_MSS_BYTES;
use super::KCP_RCV_WND;
use super::arq::{KcpSendState, KcpSender};
use super::arq_window::KCP_WND_PROBE_INTERVAL_MS;
use super::segment::{KcpCommand, KcpSegment};

/// 造一个装了 `count` 段（每段满 MSS）的发送队列，conv 固定 21。
fn sender_with(count: usize) -> KcpSender {
    let mut sender = KcpSender::new(21);
    let bytes = vec![0x5Au8; KCP_MSS_BYTES * count];
    let accepted = sender.push_payload(&bytes, 0);
    assert_eq!(accepted, KCP_MSS_BYTES * count);
    sender
}

#[test]
fn default_windows_are_symmetric() {
    let sender = KcpSender::new(21);
    assert_eq!(sender.peer_wnd, KCP_RCV_WND);
    assert_eq!(sender.local_rcv_wnd, KCP_RCV_WND);
    assert_eq!(sender.effective_window(), KCP_RCV_WND);
}

#[test]
fn outbound_headers_advertise_local_receive_window() {
    let mut sender = sender_with(2);
    sender.set_local_rcv_wnd(77);

    let out = sender.update(0);

    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|item| item.segment.wnd == 77));
    assert!(out.iter().all(|item| item.segment.cmd == KcpCommand::Push));
}

#[test]
fn zero_peer_window_holds_new_segments() {
    let mut sender = sender_with(2);
    sender.apply_peer_wnd(0);

    let out = sender.update(0);

    // 没有 Push 出网，只返回一个窗口探测；队列原样留在本地。
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].segment.cmd, KcpCommand::WindowAsk);
    assert_eq!(sender.snd_nxt, 0);
    assert!(sender.buf.iter().all(|entry| entry.state == KcpSendState::Queued));
    assert_eq!(sender.available_window(), 0);
}

#[test]
fn window_probe_is_rate_limited() {
    let mut sender = sender_with(1);
    sender.apply_peer_wnd(0);

    assert!(sender.window_probe(0).is_some());
    assert!(sender.window_probe(KCP_WND_PROBE_INTERVAL_MS - 1).is_none());
    assert!(sender.window_probe(KCP_WND_PROBE_INTERVAL_MS).is_some());
}

#[test]
fn window_probe_skips_when_queue_empty_or_peer_has_room() {
    let mut sender = KcpSender::new(21);
    assert!(sender.window_probe(0).is_none());

    let bytes = vec![0x11u8; KCP_MSS_BYTES];
    sender.push_payload(&bytes, 0);
    assert!(sender.window_probe(0).is_none());

    sender.apply_peer_wnd(0);
    assert!(sender.window_probe(0).is_some());
}

#[test]
fn probe_segment_carries_own_window_and_una() {
    let mut sender = sender_with(2);
    sender.update(0);
    sender.input_ack(0, 10);
    sender.set_local_rcv_wnd(64);
    sender.apply_peer_wnd(0);

    let probe = sender.window_probe(50).expect("应产出探测段");

    assert_eq!(probe.segment.cmd, KcpCommand::WindowAsk);
    assert_eq!(probe.segment.sn, sender.snd_una);
    assert_eq!(probe.segment.una, sender.snd_una);
    assert_eq!(probe.segment.wnd, 64);
    assert!(probe.payload.is_empty());
}

#[test]
fn restoring_peer_window_releases_held_segments() {
    let mut sender = sender_with(2);
    sender.apply_peer_wnd(0);
    assert_eq!(sender.update(0).len(), 1);

    sender.observe_peer_segment(&KcpSegment {
        conv: 21,
        cmd: KcpCommand::WindowSize,
        frg: 0,
        wnd: 8,
        ts: 20,
        sn: 0,
        una: 0,
    });
    let out = sender.update(20);

    assert_eq!(out.len(), 2);
    assert_eq!(out[0].segment.sn, 0);
    assert_eq!(out[1].segment.sn, 1);
}

#[test]
fn ack_with_window_updates_gate_and_advances_una() {
    let mut sender = sender_with(3);
    sender.window = 1;
    sender.update(0);

    sender.input_ack_wnd(0, 1, 10);

    assert_eq!(sender.peer_wnd, 1);
    assert_eq!(sender.snd_una, 1);
    assert_eq!(sender.effective_window(), 1);
    // 窗口只剩 1 段：下一拍只放行一段，其余继续排队。
    let out = sender.update(10);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].segment.sn, 1);
}

#[test]
fn effective_window_takes_smaller_side() {
    let mut sender = KcpSender::new(21);
    sender.window = 64;
    sender.apply_peer_wnd(200);
    assert_eq!(sender.effective_window(), 64);

    sender.apply_peer_wnd(16);
    assert_eq!(sender.effective_window(), 16);
}
