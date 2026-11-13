use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use red_cell_common::crypto::ecdh::{ListenerKeypair, build_registration_packet};
use red_cell_common::demon::{ArchonEnvelope, DemonCommand};
use sqlx::Row;

use smartlink_core::AgentRegistry;
use smartlink_core::database::{Database, DbMasterKey, EcdhRepository};
use smartlink_core::dispatch::CommandDispatcher;
use smartlink_core::events::EventBus;

use super::classify::process_ecdh_packet;
use super::parse::parse_seq_num_prefix;
use super::registration::process_ecdh_registration;
use super::session::{EcdhSessionContext, process_ecdh_session};
use super::types::EcdhOutcome;
use crate::listeners::http::test_helpers::build_ecdh_metadata;

async fn test_ecdh_db() -> (Database, EcdhRepository) {
    let db = Database::connect_in_memory().await.expect("db");
    let master_key = Arc::new(DbMasterKey::random().expect("master key"));
    let repo = EcdhRepository::new(db.pool().clone(), master_key);
    (db, repo)
}

/// Build the fixed scaffolding shared by the `process_ecdh_packet`
/// integration tests: an in-memory database, registry, event bus,
/// dispatcher, and listener keypair.
async fn ecdh_test_fixture()
-> (Database, AgentRegistry, EventBus, CommandDispatcher, ListenerKeypair) {
    let db = Database::connect_in_memory().await.expect("db");
    let registry = AgentRegistry::new(db.clone());
    let events = EventBus::default();
    let dispatcher = CommandDispatcher::new();
    let keypair = ListenerKeypair::generate().expect("keypair");
    (db, registry, events, dispatcher, keypair)
}

/// 用 `keypair` 构造的密码学有效注册包，但其元数据无法通过
/// `parse_ecdh_agent_metadata`，用于覆盖“解密成功但元数据非法”的路径。
fn valid_registration_body(keypair: &ListenerKeypair) -> Vec<u8> {
    let (packet, _session_key) =
        build_registration_packet(&keypair.public_bytes, b"unused-metadata")
            .expect("build ECDH registration packet");
    packet
}

/// 监听器没有密钥对时，注册形状的包必须归类为“非 ECDH”，
/// 交回 Demon 传输路径处理，且不能报错。
#[tokio::test]
async fn process_ecdh_packet_without_keypair_falls_through_to_demon() {
    let (db, registry, events, dispatcher, _keypair) = ecdh_test_fixture().await;
    let body = vec![0x11_u8; 64];
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 200));

    let result =
        process_ecdh_packet("test-listener", None, &registry, &db, &events, &dispatcher, &body, ip)
            .await;

    assert!(
        matches!(result, Ok(EcdhOutcome::NotEcdh)),
        "missing keypair must fall through to Demon transport; got: {result:?}"
    );
}

async fn query_last_seen(db: &Database, conn_id: &[u8; 16]) -> i64 {
    sqlx::query("SELECT last_seen FROM ts_ecdh_sessions WHERE connection_id = ?")
        .bind(conn_id.as_slice())
        .fetch_one(db.pool())
        .await
        .expect("row")
        .get(0)
}

/// Invalid ciphertext must not advance `last_seen` — regression for the
/// pre-auth touch_session bug.
#[tokio::test]
async fn invalid_ciphertext_does_not_refresh_last_seen() {
    let (db, repo) = test_ecdh_db().await;
    let conn_id = red_cell_common::crypto::ecdh::ConnectionId::generate().expect("conn_id");
    let session_key = [0u8; 32];
    repo.store_session(&conn_id, 1, &session_key).await.expect("store");

    let last_seen_before = query_last_seen(&db, &conn_id.0).await;

    // Build a body: [connection_id: 16] | [nonce: 12] | [garbage ciphertext: 1] | [bad tag: 16]
    let mut body = Vec::with_capacity(16 + 12 + 1 + 16);
    body.extend_from_slice(&conn_id.0);
    body.extend_from_slice(&[0u8; 12]); // nonce
    body.push(0xAB); // ciphertext byte
    body.extend_from_slice(&[0u8; 16]); // bad tag

    let registry = AgentRegistry::new(db.clone());
    let dispatcher = CommandDispatcher::new();
    let events = EventBus::default();
    let result = process_ecdh_session(
        &body,
        &session_key,
        1,
        &conn_id.0,
        EcdhSessionContext {
            ecdh_db: repo,
            registry: &registry,
            dispatcher: &dispatcher,
            events: &events,
            listener_name: "test-listener",
        },
    )
    .await;
    assert!(result.is_err(), "expected decrypt failure");

    let last_seen_after = query_last_seen(&db, &conn_id.0).await;
    assert_eq!(last_seen_before, last_seen_after, "last_seen must not change on failed auth");
}

#[test]
fn parse_seq_num_prefix_round_trips() {
    let seq: u64 = 0xDEAD_BEEF_1234_5678;
    let payload = b"hello world";
    let mut buf = seq.to_le_bytes().to_vec();
    buf.extend_from_slice(payload);

    let (got_seq, got_payload) = parse_seq_num_prefix(&buf).expect("parse");
    assert_eq!(got_seq, seq);
    assert_eq!(got_payload, payload);
}

#[test]
fn parse_seq_num_prefix_zero() {
    let mut buf = 0u64.to_le_bytes().to_vec();
    buf.push(0xAB);
    let (seq, rest) = parse_seq_num_prefix(&buf).expect("parse");
    assert_eq!(seq, 0);
    assert_eq!(rest, &[0xAB]);
}

#[test]
fn parse_seq_num_prefix_exact_8_bytes() {
    let buf = 42u64.to_le_bytes().to_vec();
    let (seq, rest) = parse_seq_num_prefix(&buf).expect("parse");
    assert_eq!(seq, 42);
    assert!(rest.is_empty());
}

#[test]
fn parse_seq_num_prefix_too_short_fails() {
    assert!(parse_seq_num_prefix(&[0u8; 7]).is_err());
    assert!(parse_seq_num_prefix(&[]).is_err());
}

// ── ECDH registration seq_protected persistence ─────────────────────

fn build_ecdh_init_metadata(agent_id: u32, ext_flags: u32) -> Vec<u8> {
    build_ecdh_metadata(agent_id, "wkstn-01", "10.0.0.25", 1337, 1338, 1, ext_flags)
}

/// Regression for red-cell-c2-pivna: an ECDH registration that sets
/// `INIT_EXT_SEQ_PROTECTED` must register the agent with
/// `seq_protected = true` both in the in-memory registry and in the
/// persisted row, so `handle_checkin` does not emit a bogus replay
/// warning and any future logic keyed off `is_seq_protected()` sees
/// the correct state.
#[tokio::test]
async fn ecdh_registration_persists_seq_protected_flag() {
    use smartlink_core::demon::{INIT_EXT_MONOTONIC_CTR, INIT_EXT_SEQ_PROTECTED};

    let (db, registry, events, _dispatcher, keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xFEED_BEEF;
    let metadata =
        build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR | INIT_EXT_SEQ_PROTECTED);
    let (packet, _session_key) =
        build_registration_packet(&keypair.public_bytes, &metadata).expect("build packet");
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99));
    let dispatcher = CommandDispatcher::new();
    let resp = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &packet,
        ip,
    )
    .await
    .expect("registration should succeed");
    assert!(
        matches!(resp, EcdhOutcome::Handled(_)),
        "expected registration response; got: {resp:?}"
    );

    assert!(
        registry.is_seq_protected(agent_id).await,
        "ECDH registration with INIT_EXT_SEQ_PROTECTED must set registry.is_seq_protected = true"
    );

    let persisted =
        db.agents().get_persisted(agent_id).await.expect("db query").expect("agent row");
    assert!(
        persisted.seq_protected,
        "ECDH registration with INIT_EXT_SEQ_PROTECTED must persist seq_protected = true"
    );
}

/// Counterpart: an ECDH registration that does NOT set
/// `INIT_EXT_SEQ_PROTECTED` must leave `seq_protected = false`.
#[tokio::test]
async fn ecdh_registration_without_seq_protected_flag_defaults_false() {
    use smartlink_core::demon::INIT_EXT_MONOTONIC_CTR;

    let (db, registry, events, _dispatcher, keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xC0FF_EE01;
    let metadata = build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR);
    let (packet, _session_key) =
        build_registration_packet(&keypair.public_bytes, &metadata).expect("build packet");
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 100));
    let dispatcher = CommandDispatcher::new();
    process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &packet,
        ip,
    )
    .await
    .expect("registration should succeed");

    assert!(!registry.is_seq_protected(agent_id).await);
    let persisted =
        db.agents().get_persisted(agent_id).await.expect("db query").expect("agent row");
    assert!(!persisted.seq_protected);
}

// ── Ghost-agent rollback tests ────────────────────────────────────────

async fn count_ecdh_sessions_for_agent(db: &Database, agent_id: u32) -> i64 {
    sqlx::query("SELECT COUNT(*) FROM ts_ecdh_sessions WHERE agent_id = ?")
        .bind(i64::from(agent_id))
        .fetch_one(db.pool())
        .await
        .expect("count query")
        .get(0)
}

/// 同一 agent_id 的再次注册必须被当作“重新注册”处理，而不是返回错误。
///
/// 触发场景：teamserver 重启后监听器被重建、旧 ECDH 会话被清理，或者代理进程
/// 重启，都会让代理重新握手。注册表此时已从 SQLite 载入该 agent，如果直接
/// `insert_full` 就会返回 `DuplicateAgent`，代理将永久卡在注册重试循环里
/// （线上实测每 2 秒重试一次且被限流器拖慢，agent 再也回不来）。
///
/// 修复后要求：
/// 1. 第二次注册返回成功；
/// 2. 旧的 ECDH 会话被删除，只保留本次握手的会话（防止旧 connection_id 继续
///    可解密，也防止会话表随重连无限增长）；
/// 3. 注册表中仍然只有这一条 agent 记录。
#[tokio::test]
async fn duplicate_registration_updates_agent_and_prunes_old_session() {
    use smartlink_core::demon::INIT_EXT_MONOTONIC_CTR;

    let (db, registry, events, _dispatcher, _keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xDEAD_0001;
    let session_key = [0x42u8; 32];
    let metadata = build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR);
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 200));

    // 第一次注册必须成功。
    let result = process_ecdh_registration(
        "test-listener",
        session_key,
        &metadata,
        &registry,
        &db,
        &events,
        ip,
        None,
    )
    .await;
    assert!(result.is_ok(), "first registration must succeed; got: {result:?}");
    assert_eq!(count_ecdh_sessions_for_agent(&db, agent_id).await, 1);

    // 第二次注册（同一 agent_id，新握手）必须是重新注册而不是失败。
    let second_key = [0x43u8; 32];
    let second = process_ecdh_registration(
        "test-listener",
        second_key,
        &metadata,
        &registry,
        &db,
        &events,
        ip,
        None,
    )
    .await;
    assert!(second.is_ok(), "re-registration must succeed; got: {second:?}");
    assert_eq!(second.expect("re-registration response").agent_id, agent_id);

    // 旧会话必须被清理，只留下本次握手的会话。
    assert_eq!(
        count_ecdh_sessions_for_agent(&db, agent_id).await,
        1,
        "re-registration must prune the previous ECDH session"
    );
    let persisted_key = db
        .ecdh()
        .get_session_key_by_agent_id(agent_id)
        .await
        .expect("session key lookup")
        .expect("session must exist after re-registration");
    assert_eq!(persisted_key, second_key, "the surviving session must be the new one");

    // 注册表中仍然只有这一条记录。
    let agent = registry.get(agent_id).await.expect("agent must remain registered");
    assert_eq!(agent.agent_id, agent_id);
}

/// Replaying an identical registration packet within the replay window must be
/// rejected.  The ephemeral-pubkey+nonce fingerprint is recorded in the DB on
/// the first successful delivery; the second identical call hits the
/// `try_record_reg_fingerprint` duplicate check and returns `HandledReject`
/// (not `NotEcdh`) so the HTTP handler does not fall through to the Archon
/// transport path.
///
/// This exercises the full `process_ecdh_packet` → `classify.rs` path and
/// catches regressions in fingerprint-slice extraction (wrong offset or length
/// would record a different fingerprint and allow the replay through).
#[tokio::test]
async fn reg_replay_within_window_rejected() {
    use smartlink_core::demon::INIT_EXT_MONOTONIC_CTR;

    let (db, registry, events, dispatcher, keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xDEAD_CAFE;
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 101));
    let metadata = build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR);
    let (packet, _session_key) =
        build_registration_packet(&keypair.public_bytes, &metadata).expect("build packet");

    // First call: valid registration — fingerprint recorded, agent registered.
    let first = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &packet,
        ip,
    )
    .await
    .expect("first registration should not error");
    assert!(
        matches!(first, EcdhOutcome::Handled(_)),
        "first registration must be accepted; got: {first:?}"
    );

    // Second call with identical bytes — fingerprint already in DB, replay rejected.
    let second = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &packet,
        ip,
    )
    .await
    .expect("replay call should not error");
    assert!(
        matches!(second, EcdhOutcome::HandledReject),
        "replayed packet must be rejected with HandledReject (not NotEcdh); got: {second:?}"
    );
}

/// When `try_record_reg_fingerprint` cannot reach the database (pool closed),
/// `process_ecdh_packet` must fail closed — returning `HandledReject` instead
/// of falling through to the Archon path without replay protection.
#[tokio::test]
async fn process_ecdh_packet_fails_closed_on_replay_db_error() {
    let (db, registry, events, dispatcher, keypair) = ecdh_test_fixture().await;
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77));

    // Build a cryptographically valid packet so it passes AEAD + timestamp
    // checks and reaches the replay-fingerprint DB call.
    let body = valid_registration_body(&keypair);

    // Drop the replay table so the fingerprint insert fails while session lookups still succeed.
    sqlx::query("DROP TABLE ts_ecdh_reg_nonces")
        .execute(db.pool())
        .await
        .expect("drop replay table");

    let result = process_ecdh_packet(
        "test-listener",
        Some(&keypair),
        &registry,
        &db,
        &events,
        &dispatcher,
        &body,
        ip,
    )
    .await;

    assert!(
        matches!(result, Ok(EcdhOutcome::HandledReject)),
        "DB error during replay guard must return HandledReject (fail-closed, not NotEcdh); got: {result:?}"
    );
}

/// A successful registration must commit both the agent row and the ECDH
/// session row — verify the happy path end-to-end via the internal
/// `process_ecdh_registration` helper.
#[tokio::test]
async fn successful_registration_commits_agent_and_session() {
    use smartlink_core::demon::INIT_EXT_MONOTONIC_CTR;

    let (db, registry, events, _dispatcher, _keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xDEAD_0002;
    let session_key = [0x43u8; 32];
    let metadata = build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR);
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 201));

    let result = process_ecdh_registration(
        "test-listener",
        session_key,
        &metadata,
        &registry,
        &db,
        &events,
        ip,
        None,
    )
    .await;
    assert!(result.is_ok(), "registration must succeed; got: {result:?}");

    assert!(
        registry.get(agent_id).await.is_some(),
        "agent must be registered in the in-memory registry"
    );
    assert_eq!(
        count_ecdh_sessions_for_agent(&db, agent_id).await,
        1,
        "exactly one ECDH session row must exist"
    );
    let persisted =
        db.agents().get_persisted(agent_id).await.expect("db query").expect("agent row");
    assert_eq!(persisted.info.agent_id, agent_id);
}

/// `process_ecdh_registration` must populate `agent_id` and `session_key` on
/// the returned `EcdhResponse` so the handler can write corpus entries without
/// an extra registry lookup.
#[tokio::test]
async fn ecdh_registration_response_carries_agent_id_and_session_key() {
    use smartlink_core::demon::INIT_EXT_MONOTONIC_CTR;

    let (db, registry, events, _dispatcher, _keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xC0_DE_00_01;
    let session_key = [0x77u8; 32];
    let metadata = build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR);
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77));

    let resp = process_ecdh_registration(
        "test-listener",
        session_key,
        &metadata,
        &registry,
        &db,
        &events,
        ip,
        None,
    )
    .await
    .expect("registration must succeed");

    assert_eq!(resp.agent_id, agent_id, "EcdhResponse.agent_id must match the registered agent");
    assert_eq!(
        resp.session_key, session_key,
        "EcdhResponse.session_key must carry the ECDH session key"
    );
    assert!(!resp.payload.is_empty(), "EcdhResponse.payload must be non-empty");
}

/// Simulates the corpus-write logic that runs inside `handler.rs` when
/// `EcdhOutcome::Handled` is returned: verifies that `record_packet` (RX + TX)
/// and `write_session_keys_once` produce the expected files under the agent
/// subdirectory when the data comes from an `EcdhResponse`.
///
/// This complements the `CorpusCapture` unit tests in `corpus_capture.rs`
/// by coupling them to the fields we added to `EcdhResponse` in this bug fix.
#[tokio::test]
async fn ecdh_handled_path_writes_corpus_files() {
    use red_cell_common::corpus::{CorpusAgentType, CorpusPacketDir, CorpusSessionKeys};
    use tempfile::TempDir;

    use smartlink_core::corpus_capture::{CorpusCapture, bytes_to_hex};
    use smartlink_core::demon::INIT_EXT_MONOTONIC_CTR;

    let (db, registry, events, _dispatcher, _keypair) = ecdh_test_fixture().await;
    let agent_id: u32 = 0xC0_DE_00_02;
    let session_key = [0xABu8; 32];
    let metadata = build_ecdh_init_metadata(agent_id, INIT_EXT_MONOTONIC_CTR);
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 78));

    let resp = process_ecdh_registration(
        "test-listener",
        session_key,
        &metadata,
        &registry,
        &db,
        &events,
        ip,
        None,
    )
    .await
    .expect("registration must succeed");

    let tmp = TempDir::new().expect("tempdir");
    let corpus = CorpusCapture::new(tmp.path().to_path_buf(), CorpusAgentType::Archon);

    let fake_rx = b"fake-ecdh-registration-ciphertext";
    corpus.record_packet(resp.agent_id, CorpusPacketDir::Rx, fake_rx, None).await;
    corpus.record_packet(resp.agent_id, CorpusPacketDir::Tx, &resp.payload, None).await;

    let keys = CorpusSessionKeys::new_gcm(
        bytes_to_hex(&resp.session_key),
        format!("0x{:08x}", resp.agent_id),
        None,
    );
    corpus.write_session_keys_once(resp.agent_id, keys).await;

    let agent_dir = tmp.path().join("archon").join(format!("{:08x}", resp.agent_id));
    assert!(agent_dir.join("0000.bin").exists(), "RX corpus packet must be written as 0000.bin");
    assert!(
        agent_dir.join("0000.meta.json").exists(),
        "RX corpus meta must be written as 0000.meta.json"
    );
    assert!(agent_dir.join("0001.bin").exists(), "TX corpus packet must be written as 0001.bin");
    assert!(
        agent_dir.join("0001.meta.json").exists(),
        "TX corpus meta must be written as 0001.meta.json"
    );
    assert!(agent_dir.join("session.keys.json").exists(), "session.keys.json must be written");

    let keys_json = std::fs::read_to_string(agent_dir.join("session.keys.json"))
        .expect("read session.keys.json");
    let parsed: serde_json::Value =
        serde_json::from_str(&keys_json).expect("session.keys.json must be valid JSON");
    let expected_key_hex = bytes_to_hex(&session_key);
    assert_eq!(
        parsed["aes_key_hex"].as_str().expect("aes_key_hex"),
        expected_key_hex,
        "session.keys.json must embed the ECDH session key"
    );
    assert_eq!(
        parsed["agent_id_hex"].as_str().expect("agent_id_hex"),
        format!("0x{agent_id:08x}"),
        "session.keys.json must embed the correct agent_id"
    );
    assert!(
        parsed["aes_iv_hex"].is_null(),
        "ECDH (GCM) session must have null aes_iv_hex — nonce is per-packet"
    );
    assert!(
        parsed["monotonic_ctr"].is_null(),
        "ECDH (GCM) session must have null monotonic_ctr — concept does not apply to GCM"
    );
    assert!(
        parsed["initial_ctr_block_offset"].is_null(),
        "ECDH (GCM) session must have null initial_ctr_block_offset — concept does not apply to GCM"
    );
    assert_eq!(
        parsed["encryption_scheme"].as_str().expect("encryption_scheme"),
        "aes-256-gcm",
        "ECDH session must identify as aes-256-gcm"
    );
}

// ── ECDH liveness drift tests ─────────────────────────────────────────

/// When `touch_session` fails because the DB pool is closed after the session
/// row is stored but before the liveness update, `process_ecdh_session` must
/// still return `Ok` (the agent gets a response) and must broadcast a warning
/// message describing the liveness drift.
///
/// We induce the failure by calling `process_ecdh_session` with a valid empty
/// session packet after closing the pool — `advance_seq_num` is skipped for
/// empty payloads, so the first DB call that fires is `touch_session`.
#[tokio::test]
async fn touch_session_failure_broadcasts_liveness_drift_warning() {
    use red_cell_common::crypto::ecdh::seal_session_packet;

    let (db, repo) = test_ecdh_db().await;
    let conn_id = red_cell_common::crypto::ecdh::ConnectionId::generate().expect("conn_id");
    let session_key = [0x11u8; 32];
    let agent_id: u32 = 0xCAFE_0001;

    repo.store_session(&conn_id, agent_id, &session_key).await.expect("store");

    // The registry is intentionally left empty so that after the pool is closed,
    // both `touch_session` and `set_last_call_in` will fail.
    let registry = AgentRegistry::new(db.clone());
    // Use non-zero capacity so broadcast_teamserver_line retains log entries.
    let events = EventBus::new(64);
    let dispatcher = CommandDispatcher::new();

    // Build a valid empty session packet: connection_id | sealed("").
    // An empty plaintext skips seq_num advance, so touch_session is the
    // first DB write after the auth/decrypt step.
    let body = seal_session_packet(&conn_id, &session_key, b"").expect("seal");

    // Close the pool — touch_session will fail, set_last_call_in will also
    // fail (AgentNotFound), but the function must still return Ok and broadcast.
    db.close().await;

    let result = process_ecdh_session(
        &body,
        &session_key,
        agent_id,
        &conn_id.0,
        EcdhSessionContext {
            ecdh_db: repo,
            registry: &registry,
            dispatcher: &dispatcher,
            events: &events,
            listener_name: "test-listener",
        },
    )
    .await;

    assert!(result.is_ok(), "liveness update failure must not abort the session; got: {result:?}");

    // The broadcast must specifically name touch_session so the assertion fails
    // if only the set_last_call_in path fires.
    let logs = events.recent_teamserver_logs();
    let got_drift_warning = logs.iter().any(|msg| {
        if let red_cell_common::operator::OperatorMessage::TeamserverLog(m) = msg {
            m.info.text.contains("ECDH liveness drift") && m.info.text.contains("touch_session")
        } else {
            false
        }
    });
    assert!(got_drift_warning, "a 'ECDH liveness drift: touch_session' warning must be broadcast");
}

/// When `set_last_call_in` fails because the agent is not in the in-memory
/// registry, `process_ecdh_session` must still return `Ok` (the agent gets
/// a valid response) and must broadcast a warning describing the drift.
#[tokio::test]
async fn set_last_call_in_failure_broadcasts_liveness_drift_warning() {
    use red_cell_common::crypto::ecdh::seal_session_packet;

    let (db, repo) = test_ecdh_db().await;
    let conn_id = red_cell_common::crypto::ecdh::ConnectionId::generate().expect("conn_id");
    let session_key = [0x22u8; 32];
    let agent_id: u32 = 0xCAFE_0002;

    repo.store_session(&conn_id, agent_id, &session_key).await.expect("store");

    // Do NOT register agent_id in the registry — set_last_call_in will return
    // AgentNotFound.  touch_session will succeed because the DB is still open.
    let registry = AgentRegistry::new(db.clone());
    let events = EventBus::new(64);
    let dispatcher = CommandDispatcher::new();

    let body = seal_session_packet(&conn_id, &session_key, b"").expect("seal");

    let result = process_ecdh_session(
        &body,
        &session_key,
        agent_id,
        &conn_id.0,
        EcdhSessionContext {
            ecdh_db: repo,
            registry: &registry,
            dispatcher: &dispatcher,
            events: &events,
            listener_name: "test-listener",
        },
    )
    .await;

    assert!(result.is_ok(), "set_last_call_in failure must not abort the session; got: {result:?}");

    let logs = events.recent_teamserver_logs();
    let got_drift_warning = logs.iter().any(|msg| {
        if let red_cell_common::operator::OperatorMessage::TeamserverLog(m) = msg {
            m.info.text.contains("ECDH liveness drift") && m.info.text.contains("set_last_call_in")
        } else {
            false
        }
    });
    assert!(
        got_drift_warning,
        "a 'ECDH liveness drift: set_last_call_in' warning must be broadcast"
    );
}

// ── ECDH 空轮询取任务（上传任务滞留回归） ─────────────────────────────

/// 构造一个测试用 AgentRecord。
///
/// 只填 registry 持久化必需的字段；密钥用固定字节，测试不会走 AES-CTR 分支。
fn sample_ecdh_agent(agent_id: u32) -> red_cell_common::AgentRecord {
    use red_cell_common::AgentEncryptionInfo;
    use zeroize::Zeroizing;

    red_cell_common::AgentRecord {
        agent_id,
        active: true,
        reason: "ecdh".to_owned(),
        note: String::new(),
        encryption: AgentEncryptionInfo {
            aes_key: Zeroizing::new(vec![0x42; 32]),
            aes_iv: Zeroizing::new(vec![0x24; 16]),
            monotonic_ctr: false,
        },
        hostname: "workstation".to_owned(),
        username: "neo".to_owned(),
        domain_name: "LAB".to_owned(),
        external_ip: "203.0.113.10".to_owned(),
        internal_ip: "10.0.0.10".to_owned(),
        process_name: "archon.exe".to_owned(),
        process_path: "C:\\Windows\\System32\\archon.exe".to_owned(),
        base_address: 0x1400_0000,
        process_pid: 4444,
        process_tid: 4445,
        process_ppid: 1000,
        process_arch: "x64".to_owned(),
        elevated: true,
        os_version: "Windows 11".to_owned(),
        os_build: 0,
        os_arch: "x64".to_owned(),
        sleep_delay: 5,
        sleep_jitter: 10,
        kill_date: None,
        working_hours: None,
        first_call_in: "2026-10-25T00:00:00Z".to_owned(),
        last_call_in: "2026-10-25T00:00:00Z".to_owned(),
        archon_magic: None,
    }
}

/// ECDH 空轮询（明文只有 seq_num 前缀）必须触发一次取任务。
///
/// 回归场景：agent 在线、`last_call_in` 正常刷新，但上传分块任务一直停留在
/// 队列里（`queue_position` 恒为 0）。根因是 ECDH 会话包解析出的 packages
/// 为空时 dispatcher 没有任何可派发项，`handle_get_job` 从未执行。
#[tokio::test]
async fn empty_ecdh_session_packet_dequeues_pending_job() {
    use red_cell_common::crypto::ecdh::{open_session_response, seal_session_packet};
    use red_cell_common::demon::DemonMessage;

    use smartlink_core::Job;
    use smartlink_core::SocketRelayManager;

    let (db, repo) = test_ecdh_db().await;
    let conn_id = red_cell_common::crypto::ecdh::ConnectionId::generate().expect("conn_id");
    let session_key = [0x5Au8; 32];
    let agent_id: u32 = 0x358D_A148;

    repo.store_session(&conn_id, agent_id, &session_key).await.expect("store");

    // 标记为 ECDH 传输，让 handle_get_job 直接返回明文负载（外层 GCM 已加密）。
    let registry = AgentRegistry::new(db.clone());
    registry
        .insert_full(sample_ecdh_agent(agent_id), "null", 0, false, true, true)
        .await
        .expect("insert agent");

    let payload = vec![0xAAu8; 16];
    let job = Job {
        command: u32::from(DemonCommand::CommandMemFile),
        request_id: 0x1122_3344,
        payload: payload.clone(),
        command_line: "upload chunk".to_owned(),
        task_id: "TEST-TASK".to_owned(),
        created_at: "2026-10-25T00:00:00Z".to_owned(),
        operator: "tester".to_owned(),
    };
    registry.enqueue_job(agent_id, job.clone()).await.expect("enqueue");

    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events.clone(), db, sockets);

    // 明文只有 8 字节 seq_num 前缀 —— 正是 agent 无待回传结果时的真实轮询包。
    let body = seal_session_packet(&conn_id, &session_key, &1u64.to_le_bytes()).expect("seal");

    let response = process_ecdh_session(
        &body,
        &session_key,
        agent_id,
        &conn_id.0,
        EcdhSessionContext {
            ecdh_db: repo,
            registry: &registry,
            dispatcher: &dispatcher,
            events: &events,
            listener_name: "test-listener",
        },
    )
    .await
    .expect("session");

    let plain = open_session_response(&session_key, &response.payload).expect("decrypt response");
    let message = DemonMessage::from_bytes(&plain).expect("parse response");
    let delivered = message
        .packages
        .iter()
        .find(|p| p.command_id == job.command && p.request_id == job.request_id)
        .unwrap_or_else(|| panic!("空轮询必须取走排队任务，实际响应: {:?}", message.packages));
    assert_eq!(delivered.payload, payload, "ECDH 传输下任务负载必须原样返回");
    assert!(registry.queued_jobs(agent_id).await.expect("queued").is_empty(), "任务应已出队");
}
