//! Agent row decoding and conversion helpers.

use red_cell_common::AgentRecord;
use sqlx::FromRow;

use super::super::TeamserverError;
use super::PersistedAgent;

#[derive(Debug, FromRow)]
pub(super) struct AgentRow {
    pub(super) agent_id: i64,
    pub(super) active: i64,
    pub(super) reason: String,
    pub(super) note: String,
    pub(super) hostname: String,
    pub(super) username: String,
    pub(super) domain_name: String,
    pub(super) external_ip: String,
    pub(super) internal_ip: String,
    pub(super) process_name: String,
    pub(super) process_path: String,
    pub(super) base_address: i64,
    pub(super) process_pid: i64,
    pub(super) process_tid: i64,
    pub(super) process_ppid: i64,
    pub(super) process_arch: String,
    pub(super) elevated: i64,
    pub(super) os_version: String,
    pub(super) os_build: i64,
    pub(super) os_arch: String,
    pub(super) listener_name: String,
    pub(super) sleep_delay: i64,
    pub(super) sleep_jitter: i64,
    pub(super) kill_date: Option<i64>,
    pub(super) working_hours: Option<i64>,
    pub(super) first_call_in: String,
    pub(super) last_call_in: String,
    pub(super) last_seen_seq: i64,
    pub(super) seq_protected: i64,
    pub(super) archon_magic: Option<i64>,
    pub(super) replay_attempt_count: i64,
    pub(super) replay_lockout_until: Option<i64>,
    #[sqlx(default)]
    pub(super) persistence: String,
}

pub(super) fn row_to_agent_record(row: &AgentRow) -> Result<AgentRecord, TeamserverError> {
    Ok(AgentRecord {
        agent_id: super::super::u32_from_i64("agent_id", row.agent_id)?,
        active: super::super::bool_from_i64("active", row.active)?,
        reason: row.reason.clone(),
        note: row.note.clone(),
        hostname: row.hostname.clone(),
        username: row.username.clone(),
        domain_name: row.domain_name.clone(),
        external_ip: row.external_ip.clone(),
        internal_ip: row.internal_ip.clone(),
        process_name: row.process_name.clone(),
        process_path: row.process_path.clone(),
        base_address: super::super::u64_from_i64("base_address", row.base_address)?,
        process_pid: super::super::u32_from_i64("process_pid", row.process_pid)?,
        process_tid: super::super::u32_from_i64("process_tid", row.process_tid)?,
        process_ppid: super::super::u32_from_i64("process_ppid", row.process_ppid)?,
        process_arch: row.process_arch.clone(),
        elevated: super::super::bool_from_i64("elevated", row.elevated)?,
        os_version: row.os_version.clone(),
        os_build: super::super::u32_from_i64("os_build", row.os_build)?,
        os_arch: row.os_arch.clone(),
        sleep_delay: super::super::u32_from_i64("sleep_delay", row.sleep_delay)?,
        sleep_jitter: super::super::u32_from_i64("sleep_jitter", row.sleep_jitter)?,
        kill_date: row.kill_date,
        working_hours: row.working_hours.map(i32::try_from).transpose().map_err(|_| {
            super::super::invalid_value("working_hours", "value does not fit in i32")
        })?,
        first_call_in: row.first_call_in.clone(),
        last_call_in: row.last_call_in.clone(),
        archon_magic: row.archon_magic.map(u32::try_from).transpose().map_err(|_| {
            super::super::invalid_value("archon_magic", "value does not fit in u32")
        })?,
    })
}

pub(super) fn row_to_persisted_agent(row: AgentRow) -> Result<PersistedAgent, TeamserverError> {
    let last_seen_seq = super::super::u64_from_i64("last_seen_seq", row.last_seen_seq)?;
    let seq_protected = super::super::bool_from_i64("seq_protected", row.seq_protected)?;
    let replay_attempt_count =
        super::super::u32_from_i64("replay_attempt_count", row.replay_attempt_count)?;
    let replay_lockout_until = row.replay_lockout_until;
    let listener_name = row.listener_name.clone();
    let persistence = super::parse_persistence_column(&row.persistence);
    let info = row_to_agent_record(&row)?;
    Ok(PersistedAgent {
        info,
        listener_name,
        last_seen_seq,
        seq_protected,
        replay_attempt_count,
        replay_lockout_until,
        persistence,
    })
}
