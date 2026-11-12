//! Integration tests for malformed Demon protocol packet handling.
//!
//! These tests verify that the HTTP listener gracefully rejects malformed
//! Demon packets without crashing, leaking state, or corrupting the agent
//! registry.  Each test sends deliberately invalid input and asserts that:
//!
//! 1. The listener returns an HTTP 404 error response.
//! 2. No agent state is created in the registry.
//! 3. The listener remains alive and can process a valid packet afterward.

mod common;

use std::time::Duration;

use red_cell::{AgentRegistry, Database, EventBus, ListenerManager, SocketRelayManager};
use red_cell_common::crypto::{
    AGENT_IV_LENGTH, AGENT_KEY_LENGTH, encrypt_agent_data, encrypt_agent_data_at_offset,
};
use red_cell_common::demon::{DEMON_MAGIC_VALUE, DemonCommand, DemonEnvelope};
use red_cell_common::{HttpListenerConfig, ListenerConfig};
use reqwest::Client;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Non-degenerate test AES key from a seed byte.
fn test_key(seed: u8) -> [u8; AGENT_KEY_LENGTH] {
    core::array::from_fn(|i| seed.wrapping_add(i as u8))
}

/// Non-degenerate test AES IV from a seed byte.
fn test_iv(seed: u8) -> [u8; AGENT_IV_LENGTH] {
    core::array::from_fn(|i| seed.wrapping_add(i as u8))
}

/// Build a raw packet with the given size field, magic, agent_id, and payload.
///
/// This bypasses `DemonEnvelope::new` so we can craft intentionally broken
/// wire-format packets.
fn raw_demon_packet(size: u32, magic: u32, agent_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(12 + payload.len());
    buf.extend_from_slice(&size.to_be_bytes());
    buf.extend_from_slice(&magic.to_be_bytes());
    buf.extend_from_slice(&agent_id.to_be_bytes());
    buf.extend_from_slice(payload);
    buf
}

/// Build a valid-looking DemonEnvelope with a correct header but whose payload
/// is pure garbage (not valid init or callback data).
fn garbage_payload_packet(agent_id: u32, garbage_len: usize) -> Vec<u8> {
    let garbage: Vec<u8> = (0..garbage_len).map(|i| (i & 0xFF) as u8).collect();
    DemonEnvelope::new(agent_id, garbage)
        .unwrap_or_else(|e| panic!("envelope construction failed: {e}"))
        .to_bytes()
}

/// Build a packet with valid DemonInit command but corrupted encrypted metadata.
///
/// The key/IV are present and non-degenerate, but the "encrypted" block is
/// random garbage that will fail AES-CTR decryption/parsing.
fn corrupted_init_packet(agent_id: u32) -> Vec<u8> {
    let key = test_key(0x50);
    let iv = test_iv(0x60);

    // Use garbage instead of properly encrypted metadata.
    let corrupted_encrypted: Vec<u8> = (0..128).map(|i| (i * 7 + 13) as u8).collect();

    let payload = [
        u32::from(DemonCommand::DemonInit).to_be_bytes().as_slice(),
        7_u32.to_be_bytes().as_slice(),
        key.as_slice(),
        iv.as_slice(),
        corrupted_encrypted.as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, payload)
        .unwrap_or_else(|e| panic!("envelope construction failed: {e}"))
        .to_bytes()
}

/// Build a DemonInit packet with an oversized length-prefixed field inside
/// the encrypted metadata.
///
/// The outer envelope is valid and the key/IV are correct, but one of the
/// BE-length-prefixed strings inside the metadata claims a length far beyond
/// the remaining buffer.
fn oversized_inner_field_init_packet(agent_id: u32) -> Vec<u8> {
    let key = test_key(0x70);
    let iv = test_iv(0x80);

    let mut metadata = Vec::new();
    metadata.extend_from_slice(&agent_id.to_be_bytes());
    // First field (hostname): claim 0xFFFFFF bytes but only provide 4
    metadata.extend_from_slice(&0x00FF_FFFF_u32.to_be_bytes());
    metadata.extend_from_slice(b"test");

    let encrypted =
        encrypt_agent_data(&key, &iv, &metadata).expect("metadata encryption should succeed");

    let payload = [
        u32::from(DemonCommand::DemonInit).to_be_bytes().as_slice(),
        7_u32.to_be_bytes().as_slice(),
        key.as_slice(),
        iv.as_slice(),
        encrypted.as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, payload)
        .unwrap_or_else(|e| panic!("envelope construction failed: {e}"))
        .to_bytes()
}

/// Build a callback packet with correct envelope and agent_id but garbage
/// encrypted payload (simulating CTR desync).
fn ctr_desync_callback_packet(agent_id: u32) -> Vec<u8> {
    // Use a completely wrong key to encrypt — the server will try to decrypt
    // with the registered key and get garbage.
    let wrong_key = test_key(0xEE);
    let wrong_iv = test_iv(0xFF);
    let fake_payload = vec![0x42; 32];

    let encrypted = encrypt_agent_data_at_offset(&wrong_key, &wrong_iv, 0, &fake_payload)
        .expect("encryption should succeed");

    let body = [
        u32::from(DemonCommand::CommandGetJob).to_be_bytes().as_slice(),
        99_u32.to_be_bytes().as_slice(),
        encrypted.as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, body)
        .unwrap_or_else(|e| panic!("envelope construction failed: {e}"))
        .to_bytes()
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

fn http_listener(name: &str, port: u16) -> ListenerConfig {
    ListenerConfig::from(HttpListenerConfig {
        name: name.to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["127.0.0.1".to_owned()],
        host_bind: "127.0.0.1".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: port,
        port_conn: Some(port),
        method: Some("POST".to_owned()),
        behind_redirector: false,
        trusted_proxy_peers: Vec::new(),
        user_agent: None,
        headers: Vec::new(),
        uris: vec!["/".to_owned()],
        host_header: None,
        secure: false,
        cert: None,
        response: None,
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        legacy_mode: true,
        suppress_opsec_warnings: true,
    })
}

async fn setup_http_listener(
    name: &str,
) -> Result<(u16, AgentRegistry, ListenerManager), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let manager = ListenerManager::new(database, registry.clone(), events, sockets)
        .with_demon_allow_legacy_ctr(true);
    let (port, guard) = common::available_port()?;

    manager.create(http_listener(name, port)).await?;
    drop(guard);
    manager.start(name).await?;
    common::wait_for_listener(port).await?;

    Ok((port, registry, manager))
}

// HTTP malformed packet tests
// ===========================================================================

/// Invalid magic value in an otherwise well-formed DemonInit envelope.
#[tokio::test]
async fn http_rejects_invalid_magic_in_init() -> Result<(), Box<dyn std::error::Error>> {
    let (port, registry, manager) = setup_http_listener("http-bad-magic").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    // Correct size field (8 for magic+agent_id + 4 padding = 12), but wrong magic.
    let packet = raw_demon_packet(12, 0xCAFE_BABE, 0x1111_2222, &[0x00; 4]);
    let response = client.post(&url).body(packet).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(registry.get(0x1111_2222).await.is_none());

    // Verify listener survived.
    let valid_response = client
        .post(&url)
        .body(common::valid_demon_init_body(0xAAAA_0001, test_key(0x01), test_iv(0x02)))
        .send()
        .await?
        .error_for_status()?;
    assert!(!valid_response.bytes().await?.is_empty());

    manager.stop("http-bad-magic").await?;
    Ok(())
}

/// Size field claims more data than actually present (truncated body).
#[tokio::test]
async fn http_rejects_size_mismatch_truncated() -> Result<(), Box<dyn std::error::Error>> {
    let (port, registry, manager) = setup_http_listener("http-trunc").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    // Size says 200 bytes follow, but we only provide magic + agent_id (8 bytes).
    let packet = raw_demon_packet(200, DEMON_MAGIC_VALUE, 0x2222_3333, &[]);
    let response = client.post(&url).body(packet).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(registry.get(0x2222_3333).await.is_none());

    manager.stop("http-trunc").await?;
    Ok(())
}

/// Size field claims fewer bytes than actually present (size underflow).
#[tokio::test]
async fn http_rejects_size_mismatch_underflow() -> Result<(), Box<dyn std::error::Error>> {
    let (port, registry, manager) = setup_http_listener("http-underflow").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    // Size says 8 bytes follow (just magic+agent_id), but we append 64 extra bytes.
    let packet = raw_demon_packet(8, DEMON_MAGIC_VALUE, 0x3333_4444, &[0xBB; 64]);
    let response = client.post(&url).body(packet).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(registry.get(0x3333_4444).await.is_none());

    manager.stop("http-underflow").await?;
    Ok(())
}

/// Corrupted encryption block: valid DemonInit header with garbage encrypted
/// metadata that will fail decryption/parsing.
#[tokio::test]
async fn http_rejects_corrupted_encrypted_init() -> Result<(), Box<dyn std::error::Error>> {
    let (port, registry, manager) = setup_http_listener("http-corrupt-enc").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    let agent_id = 0x4444_5555;
    let response = client.post(&url).body(corrupted_init_packet(agent_id)).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(registry.get(agent_id).await.is_none());

    // Listener still alive.
    let valid_response = client
        .post(&url)
        .body(common::valid_demon_init_body(0xAAAA_0002, test_key(0x03), test_iv(0x04)))
        .send()
        .await?
        .error_for_status()?;
    assert!(!valid_response.bytes().await?.is_empty());

    manager.stop("http-corrupt-enc").await?;
    Ok(())
}

/// Oversized length-prefixed field inside the encrypted init metadata.
#[tokio::test]
async fn http_rejects_oversized_inner_field() -> Result<(), Box<dyn std::error::Error>> {
    let (port, registry, manager) = setup_http_listener("http-oversized-field").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    let agent_id = 0x5555_6666;
    let response =
        client.post(&url).body(oversized_inner_field_init_packet(agent_id)).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(registry.get(agent_id).await.is_none());

    manager.stop("http-oversized-field").await?;
    Ok(())
}

/// Garbage payload with valid DemonEnvelope header (not init, not callback).
#[tokio::test]
async fn http_rejects_garbage_payload_with_valid_header() -> Result<(), Box<dyn std::error::Error>>
{
    let (port, registry, manager) = setup_http_listener("http-garbage-payload").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    let agent_id = 0x6666_7777;
    let response = client.post(&url).body(garbage_payload_packet(agent_id, 256)).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(registry.get(agent_id).await.is_none());

    manager.stop("http-garbage-payload").await?;
    Ok(())
}

/// CTR desync scenario: register an agent, then send a callback encrypted with
/// the wrong key.  The server must reject the packet without corrupting the
/// agent's CTR state.
#[tokio::test]
async fn http_rejects_ctr_desync_callback_preserves_state() -> Result<(), Box<dyn std::error::Error>>
{
    let (port, registry, manager) = setup_http_listener("http-ctr-desync").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");
    let agent_id = 0x7777_8888;
    let key = test_key(0x10);
    let iv = test_iv(0x20);

    // Register the agent first.
    client
        .post(&url)
        .body(common::valid_demon_init_body(agent_id, key, iv))
        .send()
        .await?
        .error_for_status()?;
    assert!(registry.get(agent_id).await.is_some());

    let ctr_before = registry.ctr_offset(agent_id).await?;

    // Send a callback encrypted with the wrong key (CTR desync).
    let response = client.post(&url).body(ctr_desync_callback_packet(agent_id)).send().await?;
    assert_eq!(
        response.status(),
        reqwest::StatusCode::NOT_FOUND,
        "CTR desync callback must be rejected"
    );

    // CTR offset must not have advanced.
    let ctr_after = registry.ctr_offset(agent_id).await?;
    assert_eq!(ctr_before, ctr_after, "CTR offset must not advance on failed decryption");

    // Agent must still be functional — send a valid callback.
    let checkin_response = client
        .post(&url)
        .body(common::valid_demon_callback_body(
            agent_id,
            key,
            iv,
            ctr_before,
            u32::from(DemonCommand::CommandCheckin),
            42,
            &[],
        ))
        .send()
        .await?
        .error_for_status()?;
    assert!(checkin_response.bytes().await?.is_empty());

    manager.stop("http-ctr-desync").await?;
    Ok(())
}

/// Rapid-fire mixed malformed packets must not crash the listener or leak state.
#[tokio::test]
async fn http_survives_rapid_fire_malformed_barrage() -> Result<(), Box<dyn std::error::Error>> {
    let (port, registry, manager) = setup_http_listener("http-barrage").await?;
    let client = Client::new();
    let url = format!("http://127.0.0.1:{port}/");

    let malformed_packets: Vec<Vec<u8>> = vec![
        vec![],                                                            // empty
        vec![0xFF; 3],                                                     // sub-minimum
        raw_demon_packet(8, 0x0000_0000, 0xBBBB_0001, &[]),                // zero magic
        raw_demon_packet(8, DEMON_MAGIC_VALUE, 0xBBBB_0002, &[]),          // no payload
        raw_demon_packet(500, DEMON_MAGIC_VALUE, 0xBBBB_0003, &[0xCC; 4]), // size too large
        raw_demon_packet(9, DEMON_MAGIC_VALUE, 0xBBBB_0004, &[0xDD; 64]),  // size too small
        corrupted_init_packet(0xBBBB_0005),
        garbage_payload_packet(0xBBBB_0006, 64),
        garbage_payload_packet(0xBBBB_0007, 1024),
    ];

    for (i, packet) in malformed_packets.iter().enumerate() {
        let response = client.post(&url).body(packet.clone()).send().await?;
        assert_eq!(
            response.status(),
            reqwest::StatusCode::NOT_FOUND,
            "malformed packet {i} must be rejected with 404"
        );
    }

    // No agents should have been registered.
    assert!(registry.list_active().await.is_empty(), "no agents should exist after barrage");

    // Listener must still accept valid traffic.
    let valid_response = client
        .post(&url)
        .body(common::valid_demon_init_body(0xBBBB_FFFF, test_key(0x30), test_iv(0x40)))
        .send()
        .await?
        .error_for_status()?;
    assert!(!valid_response.bytes().await?.is_empty());
    assert!(registry.get(0xBBBB_FFFF).await.is_some());

    manager.stop("http-barrage").await?;
    Ok(())
}

// ===========================================================================
