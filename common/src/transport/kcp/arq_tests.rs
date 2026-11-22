//! KCP ARQ 发送侧的单元测试。
//!
//! 只覆盖本轮落地的部分：RTO 估计、窗口核算、按 MSS 切段入队。ACK 处理与
//! 重传扫描的断言等它们各自落地时再补。

use super::arq::{
    KCP_DEAD_LINK_MULT, KCP_FAST_RESEND_SKIP, KCP_RTO_DEF_MS, KCP_RTO_MAX_MS, KCP_RTO_MIN_MS,
    KcpRto, KcpSendState, KcpSender,
};
use super::{KCP_DEFAULT_RESEND, KCP_MSS_BYTES, KCP_SND_WND};

#[test]
fn rto_defaults_before_any_sample() {
    let rto = KcpRto::new();
    assert_eq!(rto.srtt, 0, "还没采到样本，平滑 RTT 必须是 0");
    assert_eq!(rto.rto, KCP_RTO_DEF_MS, "无样本时用默认超时");
}

#[test]
fn rto_first_sample_sets_baseline() {
    let mut rto = KcpRto::new();
    rto.update(100);
    assert_eq!(rto.srtt, 100);
    assert_eq!(rto.rttvar, 50, "首样本偏差取 RTT 的一半");
    assert_eq!(rto.rto, 300, "rto = srtt + 4 * rttvar");
}

#[test]
fn rto_tracks_larger_sample() {
    let mut rto = KcpRto::new();
    rto.update(100);
    rto.update(400);
    assert_eq!(rto.rttvar, 125, "rttvar += (rtt - rttvar) / 4");
    assert_eq!(rto.srtt, 137, "srtt += (rtt - srtt) / 8");
    assert_eq!(rto.rto, 637);
}

#[test]
fn rto_never_below_min() {
    let mut rto = KcpRto::new();
    rto.update(0);
    assert_eq!(rto.rto, KCP_RTO_MIN_MS, "零样本必须夹到下限");
}

#[test]
fn rto_caps_at_max() {
    let mut rto = KcpRto { srtt: 1000, rttvar: 100_000, rto: 0 };
    rto.update(1000);
    assert_eq!(rto.rto, KCP_RTO_MAX_MS, "超时不允许突破上限");
}

#[test]
fn fast_resend_threshold_matches_default() {
    assert_eq!(KCP_FAST_RESEND_SKIP, KCP_DEFAULT_RESEND);
    assert_eq!(KCP_FAST_RESEND_SKIP, 2, "起步阈值锁定为 2，改动要同步 PLAN");
}

#[test]
fn dead_link_scales_with_rto() {
    let rto = KcpRto { srtt: 100, rttvar: 25, rto: 200 };
    assert_eq!(rto.dead_link_ms(), 200 * KCP_DEAD_LINK_MULT);
}

#[test]
fn push_payload_splits_on_mss_boundary() {
    let mut sender = KcpSender::new(7);
    let total_len = KCP_MSS_BYTES * 2 + 10;
    let bytes: Vec<u8> = (0..total_len).map(|i| (i % 251) as u8).collect();

    let accepted = sender.push_payload(&bytes, 1234);

    assert_eq!(accepted, total_len, "窗口充足时必须全部接收");
    assert_eq!(sender.next_sn, 3, "两整段加一尾段共三段");
    assert_eq!(sender.in_flight(), 3);
    let entries: Vec<_> = sender.buf.iter().collect();
    assert_eq!(entries.len(), 3);
    assert_eq!(
        entries.iter().map(|e| e.frg).collect::<Vec<_>>(),
        vec![2, 1, 0],
        "frg 从大到小编号，0 是最后一片"
    );
    assert_eq!(
        entries.iter().map(|e| e.payload.len()).collect::<Vec<_>>(),
        vec![KCP_MSS_BYTES, KCP_MSS_BYTES, 10]
    );
    assert!(entries.iter().all(|e| e.state == KcpSendState::Queued));
    assert!(entries.iter().all(|e| e.ts == 1234 && e.resend_ts == 1234));
    assert_eq!(&entries[2].payload[..], &bytes[KCP_MSS_BYTES * 2..], "尾段字节必须原样");
}

#[test]
fn push_payload_rejects_whole_message_when_window_is_short() {
    let mut sender = KcpSender::new(7);
    sender.window = 2;
    let bytes = vec![0xAAu8; KCP_MSS_BYTES * 3];

    let accepted = sender.push_payload(&bytes, 0);

    assert_eq!(accepted, 0, "装不下整条时必须整条拒收，绝不半条入队");
    assert!(sender.buf.is_empty(), "拒收后发送队列必须保持空");
    assert_eq!(sender.next_sn, 0, "拒收不分配序号");
    assert_eq!(sender.available_window(), 2, "拒收不占用窗口");
    assert_eq!(sender.push_payload(&bytes, 0), 0, "窗口仍不够，继续整条拒收");
}

#[test]
fn push_payload_accepts_message_that_exactly_fills_window() {
    let mut sender = KcpSender::new(7);
    sender.window = 2;
    let bytes = vec![0x55u8; KCP_MSS_BYTES * 2];

    let accepted = sender.push_payload(&bytes, 0);

    assert_eq!(accepted, KCP_MSS_BYTES * 2, "恰好填满窗口时必须整条接收");
    assert_eq!(sender.buf.len(), 2);
    assert_eq!(sender.available_window(), 0);
}

#[test]
fn push_empty_is_noop() {
    let mut sender = KcpSender::new(7);
    assert_eq!(sender.push_payload(&[], 0), 0);
    assert!(sender.buf.is_empty());
    assert_eq!(sender.next_sn, 0);
}

#[test]
fn available_window_shrinks_with_in_flight() {
    let mut sender = KcpSender::new(7);
    assert_eq!(sender.available_window(), usize::from(KCP_SND_WND));
    sender.push_payload(&vec![1u8; KCP_MSS_BYTES * 4], 0);
    assert_eq!(sender.available_window(), usize::from(KCP_SND_WND) - 4);
}

#[test]
fn sender_keeps_conv_and_starts_at_zero() {
    let sender = KcpSender::new(0xDEAD_BEEF);
    assert_eq!(sender.conv, 0xDEAD_BEEF);
    assert_eq!(sender.snd_una, 0);
    assert_eq!(sender.snd_nxt, 0);
    assert_eq!(sender.window, KCP_SND_WND);
}
