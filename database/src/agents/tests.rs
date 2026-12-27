use red_cell_common::AgentRecord;

use crate::{Database, TeamserverError};

fn stub_agent(agent_id: u32) -> AgentRecord {
    AgentRecord {
        agent_id,
        active: true,
        reason: String::new(),
        note: String::new(),
        hostname: String::new(),
        username: String::new(),
        domain_name: String::new(),
        external_ip: String::new(),
        internal_ip: String::new(),
        process_name: String::new(),
        process_path: String::new(),
        base_address: 0,
        process_pid: 0,
        process_tid: 0,
        process_ppid: 0,
        process_arch: String::new(),
        elevated: false,
        os_version: String::new(),
        os_build: 0,
        os_arch: String::new(),
        sleep_delay: 0,
        sleep_jitter: 0,
        kill_date: None,
        working_hours: None,
        first_call_in: String::new(),
        last_call_in: String::new(),
        archon_magic: None,
    }
}

#[tokio::test]
async fn create_full_persists_listener_and_seq_protected() {
    let db = Database::connect_in_memory().await.expect("db");
    let repo = db.agents();
    repo.create_full(&stub_agent(0xAA), "https-listener", true).await.expect("create_full");
    let persisted = repo.get_persisted(0xAA).await.expect("get").expect("should exist");
    assert_eq!(persisted.listener_name, "https-listener");
    assert!(persisted.seq_protected);
    assert_eq!(persisted.info.agent_id, 0xAA);
}

#[tokio::test]
async fn set_status_persists_active_and_reason() {
    let db = Database::connect_in_memory().await.expect("db");
    let repo = db.agents();
    repo.create_full(&stub_agent(0xCC), "https-listener", false).await.expect("create_full");
    repo.set_status(0xCC, false, "timed out").await.expect("set_status");
    let persisted = repo.get_persisted(0xCC).await.expect("get").expect("should exist");
    assert!(!persisted.info.active, "active should be false after set_status");
    assert_eq!(persisted.info.reason, "timed out");
    assert_eq!(persisted.listener_name, "https-listener");
}

#[tokio::test]
async fn set_status_on_missing_agent_returns_agent_not_found() {
    let db = Database::connect_in_memory().await.expect("db");
    let err = db.agents().set_status(0xDEAD, false, "gone").await.expect_err("expected Err");
    assert!(
        matches!(err, TeamserverError::AgentNotFound { agent_id } if agent_id == 0xDEAD),
        "expected AgentNotFound, got: {err:?}",
    );
    assert!(db.agents().get_persisted(0xDEAD).await.expect("get").is_none());
}

#[tokio::test]
async fn metadata_survives_create_update_and_reregister_roundtrip() {
    let db = Database::connect_in_memory().await.expect("db");
    let original = stub_agent(0x5678);
    db.agents().create(&original).await.expect("create");

    let mut updated = original.clone();
    updated.hostname = "updated-host".to_owned();
    db.agents().update(&updated).await.expect("update");
    let loaded = db.agents().get(0x5678).await.expect("get").expect("should exist");
    assert_eq!(loaded.hostname, "updated-host");

    let mut rereg = updated.clone();
    rereg.hostname = "reregistered-host".to_owned();
    db.agents().reregister_full(&rereg, "smb-pipe", true).await.expect("reregister");
    let loaded = db.agents().get(0x5678).await.expect("get").expect("should exist");
    assert_eq!(loaded.hostname, "reregistered-host");
    let persisted = db.agents().get_persisted(0x5678).await.expect("get").expect("exists");
    assert!(persisted.seq_protected);
    assert_eq!(persisted.listener_name, "smb-pipe");
}

#[tokio::test]
async fn legacy_aes_and_ctr_columns_are_dropped() {
    let db = Database::connect_in_memory().await.expect("db");
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('ts_agents')")
            .fetch_all(db.pool())
            .await
            .expect("table info");
    for legacy in
        ["aes_key", "aes_iv", "aes_key_enc", "aes_iv_enc", "ctr_block_offset", "legacy_ctr"]
    {
        assert!(!columns.iter().any(|name| name == legacy), "{legacy} column must be dropped");
    }
}
