//! Shared test helpers, builders, and fixtures for dispatch tests.

use red_cell_common::demon::{DemonCallback, DemonFilesystemCommand};

use crate::{AgentRegistry, Database};

/// Create an in-memory database + agent registry pair for unit tests.
pub(super) async fn test_db_registry() -> (Database, AgentRegistry) {
    let database = Database::connect_in_memory().await.expect("in-memory db");
    let registry = AgentRegistry::new(database.clone());
    (database, registry)
}

/// 向注册表登记一个测试 agent，让 `ts_agent_responses` 的外键有对应行。
///
/// 回执类 handler 现在是「先写 `ts_agent_responses` 再广播」，而该表的
/// `agent_id` 外键指向 `ts_agents.agent_id`。只建空库不登记 agent 会触发
/// `FOREIGN KEY constraint failed`，所以回执类用例在调用 handler 前必须先 seed。
pub(super) async fn seed_agent(registry: &AgentRegistry, agent_id: u32) {
    registry
        .insert(sample_agent_info(agent_id, test_key(b'K'), test_iv(b'I')))
        .await
        .expect("测试 agent 登记应成功");
}

// ---------------------------------------------------------------------------
// Primitive payload helpers
// ---------------------------------------------------------------------------

pub(super) fn add_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn add_u64(buf: &mut Vec<u8>, value: u64) {
    buf.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn add_bytes(buf: &mut Vec<u8>, value: &[u8]) {
    add_u32(buf, u32::try_from(value.len()).expect("test data fits in u32"));
    buf.extend_from_slice(value);
}

pub(super) fn add_utf16(buf: &mut Vec<u8>, value: &str) {
    let mut encoded: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
    encoded.extend_from_slice(&[0, 0]);
    add_bytes(buf, &encoded);
}

// ---------------------------------------------------------------------------
// Key / IV generators
// ---------------------------------------------------------------------------

/// Generate a non-degenerate test key from a seed byte.
pub(super) fn test_key(seed: u8) -> [u8; 32] {
    core::array::from_fn(|i| seed.wrapping_add(i as u8))
}

/// Generate a non-degenerate test IV from a seed byte.
pub(super) fn test_iv(seed: u8) -> [u8; 16] {
    core::array::from_fn(|i| seed.wrapping_add(i as u8))
}

// ---------------------------------------------------------------------------
// Agent record builder
// ---------------------------------------------------------------------------

pub(super) fn sample_agent_info(
    agent_id: u32,
    _key: [u8; 32],
    _iv: [u8; 16],
) -> red_cell_common::AgentRecord {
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

// ---------------------------------------------------------------------------
// Demon init envelope builder
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Beacon file payload builders
// ---------------------------------------------------------------------------

pub(super) fn beacon_file_open(file_id: u32, expected_size: u32, remote_path: &str) -> Vec<u8> {
    let mut header = Vec::new();
    header.extend_from_slice(&file_id.to_be_bytes());
    header.extend_from_slice(&expected_size.to_be_bytes());
    header.extend_from_slice(remote_path.as_bytes());
    let mut payload = Vec::new();
    add_u32(&mut payload, u32::from(DemonCallback::File));
    add_bytes(&mut payload, &header);
    payload
}

pub(super) fn beacon_file_write(file_id: u32, chunk: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&file_id.to_be_bytes());
    bytes.extend_from_slice(chunk);
    let mut payload = Vec::new();
    add_u32(&mut payload, u32::from(DemonCallback::FileWrite));
    add_bytes(&mut payload, &bytes);
    payload
}

pub(super) fn beacon_file_close(file_id: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    add_u32(&mut payload, u32::from(DemonCallback::FileClose));
    add_bytes(&mut payload, &file_id.to_be_bytes());
    payload
}

// ---------------------------------------------------------------------------
// Filesystem download payload builders
// ---------------------------------------------------------------------------

pub(super) fn filesystem_download_open(
    file_id: u32,
    expected_size: u64,
    remote_path: &str,
) -> Vec<u8> {
    let mut payload = Vec::new();
    add_u32(&mut payload, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut payload, 0);
    add_u32(&mut payload, file_id);
    add_u64(&mut payload, expected_size);
    add_utf16(&mut payload, remote_path);
    payload
}

pub(super) fn filesystem_download_write(file_id: u32, chunk: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    add_u32(&mut payload, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut payload, 1);
    add_u32(&mut payload, file_id);
    add_bytes(&mut payload, chunk);
    payload
}

pub(super) fn filesystem_download_close(file_id: u32, reason: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    add_u32(&mut payload, u32::from(DemonFilesystemCommand::Download));
    add_u32(&mut payload, 2);
    add_u32(&mut payload, file_id);
    add_u32(&mut payload, reason);
    payload
}

// ---------------------------------------------------------------------------
// Callback envelope builder
// ---------------------------------------------------------------------------
