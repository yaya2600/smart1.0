//! 「过期会话包」分类回归测试。
//!
//! 背景：master 重启会重建 `ts_ecdh_sessions`，旧 `connection_id` 不再命中。
//! 这类包既不是注册包，也不该落到 Archon/Demon 通道——否则服务端会把
//! AES-GCM 密文按 Demon 包头解析，报出 `expected <大数> bytes, got 0`，
//! 让真正的问题（会话已不存在）被误判成协议错误。

use std::net::{IpAddr, Ipv4Addr};

use red_cell_common::crypto::ecdh::ListenerKeypair;
use red_cell_common::demon::ArchonEnvelope;
use red_cell_common::wire::{NativeCommand, NativeDirection, seal_frame};

use smartlink_core::AgentRegistry;
use smartlink_core::database::Database;
use smartlink_core::dispatch::CommandDispatcher;
use smartlink_core::events::EventBus;

use super::classify::process_ecdh_packet;
use super::types::EcdhOutcome;

/// 构造分类测试所需的空环境：内存库、注册表、事件总线、调度器、监听器密钥对。
async fn fixture() -> (Database, AgentRegistry, EventBus, CommandDispatcher, ListenerKeypair) {
    let db = Database::connect_in_memory().await.expect("db");
    let registry = AgentRegistry::new(db.clone());
    let events = EventBus::default();
    let dispatcher = CommandDispatcher::new();
    let keypair = ListenerKeypair::generate().expect("keypair");
    (db, registry, events, dispatcher, keypair)
}

/// 测试用客户端 IP（文档保留段，不会与真实流量混淆）。
fn test_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77))
}

/// 合法 Native v3 帧头指向不存在的会话时必须直接拒绝，而不是回落到旧通道。
#[tokio::test]
async fn short_packet_for_unknown_session_is_rejected() {
    let (db, registry, events, dispatcher, keypair) = fixture().await;
    let body = seal_frame(
        &[0x5Au8; 32],
        NativeDirection::AgentToServer,
        NativeCommand::Session,
        0x0BAD_F00D,
        1,
        b"stale",
    )
    .expect("seal");

    let result = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &body,
        test_ip(),
    )
    .await;

    assert!(
        matches!(result, Ok(EcdhOutcome::HandledReject)),
        "短控制包指向未知会话时必须拒绝；实际: {result:?}"
    );
}

/// 长度足够但内容既不是 Archon 信封、也解不开注册包的包（例如 master 重启
/// 后代理继续发来的会话密文），同样按过期会话拒绝。
#[tokio::test]
async fn undecodable_long_packet_for_unknown_session_is_rejected() {
    let (db, registry, events, dispatcher, keypair) = fixture().await;
    let body = seal_frame(
        &[0xA5u8; 32],
        NativeDirection::AgentToServer,
        NativeCommand::Session,
        0x0BAD_F00E,
        2,
        &[0xABu8; 180],
    )
    .expect("seal");

    let result = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &body,
        test_ip(),
    )
    .await;

    assert!(
        matches!(result, Ok(EcdhOutcome::HandledReject)),
        "无会话归属且解不开注册的包必须拒绝；实际: {result:?}"
    );
}

/// 回归护栏：合法的 Archon 信封必须继续返回 `NotEcdh`，不能被「未知会话」
/// 判断误伤——否则所有 Archon 代理都会收到假的 404。
#[tokio::test]
async fn archon_envelope_still_falls_through() {
    let (db, registry, events, dispatcher, keypair) = fixture().await;
    let envelope = ArchonEnvelope::new(0x0BAD_F00D, 0xCAFE_BABE, vec![0x11_u8; 80])
        .expect("build archon envelope");
    let body = envelope.to_bytes();
    assert!(body.len() >= 68, "测试前提：信封长度需超过注册包下限");

    let result = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &body,
        test_ip(),
    )
    .await;

    assert!(
        matches!(result, Ok(EcdhOutcome::NotEcdh)),
        "Archon 信封必须继续走 Demon 通道；实际: {result:?}"
    );
}
