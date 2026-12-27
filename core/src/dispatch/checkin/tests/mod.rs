use super::super::CommandDispatchError;
use super::decode_working_hours;
use crate::{AgentRegistry, Database, EventBus};

#[test]
fn decode_working_hours_zero_and_bitmask() {
    assert_eq!(decode_working_hours(0), None);
    assert_eq!(decode_working_hours(0x00FF_00FF), Some(0x00FF_00FF));
    assert_eq!(decode_working_hours(u32::MAX), Some(-1));
}

fn sample_agent(agent_id: u32) -> red_cell_common::AgentRecord {
    red_cell_common::AgentRecord {
        agent_id,
        active: true,
        reason: String::new(),
        note: String::new(),
        hostname: "wkstn-01".to_owned(),
        username: "operator".to_owned(),
        domain_name: "lab".to_owned(),
        external_ip: "127.0.0.1".to_owned(),
        internal_ip: "10.0.0.25".to_owned(),
        process_name: "explorer.exe".to_owned(),
        process_path: "C:\\Windows\\explorer.exe".to_owned(),
        base_address: 0x1000,
        process_pid: 1337,
        process_tid: 7331,
        process_ppid: 512,
        process_arch: "x64".to_owned(),
        elevated: true,
        os_version: "Windows 11".to_owned(),
        os_build: 0,
        os_arch: "x64".to_owned(),
        sleep_delay: 10,
        sleep_jitter: 25,
        kill_date: None,
        working_hours: None,
        first_call_in: "2026-03-09T20:00:00Z".to_owned(),
        last_call_in: "2026-03-09T20:00:00Z".to_owned(),
        archon_magic: None,
    }
}

#[tokio::test]
async fn empty_checkin_updates_last_call_in_and_broadcasts() {
    let database = Database::connect_in_memory().await.expect("db");
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::new(8);
    let agent_id = 0xDEAD_0001;
    let original = sample_agent(agent_id);
    registry.insert(original.clone()).await.expect("insert");
    let mut rx = events.subscribe();

    super::handle_checkin(&registry, &events, &database, agent_id, &[])
        .await
        .expect("empty checkin");

    let updated = registry.get(agent_id).await.expect("agent exists");
    assert_eq!(updated.hostname, original.hostname);
    assert_ne!(updated.last_call_in, original.last_call_in);
    let event = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv())
        .await
        .expect("checkin must broadcast an alive update");
    assert!(event.is_some());
}

#[tokio::test]
async fn malformed_checkin_is_rejected_without_mutation() {
    let database = Database::connect_in_memory().await.expect("db");
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::new(8);
    let agent_id = 0xDEAD_0002;
    let original = sample_agent(agent_id);
    registry.insert(original.clone()).await.expect("insert");

    let err = super::handle_checkin(&registry, &events, &database, agent_id, &[0x42; 10])
        .await
        .expect_err("truncated metadata must be rejected");
    assert!(matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }));
    let unchanged = registry.get(agent_id).await.expect("agent exists");
    assert_eq!(unchanged.last_call_in, original.last_call_in);
    assert_eq!(unchanged.hostname, original.hostname);
}
