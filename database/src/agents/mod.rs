//! Agent CRUD repository.

mod row;
#[cfg(test)]
mod tests;

use red_cell_common::AgentRecord;
use sqlx::{Sqlite, SqlitePool};

use super::TeamserverError;
use row::{AgentRow, row_to_agent_record, row_to_persisted_agent};

/// Persisted agent row plus transport state needed by the in-memory registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistedAgent {
    /// Agent metadata mirrored into operator-facing APIs.
    pub info: AgentRecord,
    /// Listener that accepted the current or most recent session.
    pub listener_name: String,
    /// Last callback sequence number accepted from this agent.  `0` means no seq-protected
    /// callback has been received yet.
    pub last_seen_seq: u64,
    /// When `true`, the teamserver enforces monotonic sequence numbers on incoming callbacks.
    pub seq_protected: bool,
    /// Number of consecutive replay rejections since the last successful callback.
    /// Reset to 0 after any successful seq advance or agent re-registration.
    pub replay_attempt_count: u32,
    /// Unix timestamp (seconds) when the replay lockout expires, or `None` if not locked.
    pub replay_lockout_until: Option<i64>,
    /// 已确认安装成功的持久化方式列表（去重保序，如 `service`、`run_key`、`cron`）。
    pub persistence: Vec<String>,
}

/// 持久化列表在数据库文本列里的分隔符。
const PERSISTENCE_SEPARATOR: &str = ",";

/// 解析 `ts_agents.persistence` 文本列为去重保序的持久化方式列表。
#[must_use]
pub fn parse_persistence_column(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    for segment in raw.split(PERSISTENCE_SEPARATOR) {
        let trimmed = segment.trim();
        if trimmed.is_empty() || items.iter().any(|existing| existing == trimmed) {
            continue;
        }
        items.push(trimmed.to_owned());
    }
    items
}

/// 把持久化方式列表规范化并编码成数据库存储文本（去空、去重、保序）。
#[must_use]
pub fn encode_persistence_column(methods: &[String]) -> String {
    let mut unique = Vec::new();
    for method in methods {
        let trimmed = method.trim();
        if trimmed.is_empty() || unique.contains(&trimmed) {
            continue;
        }
        unique.push(trimmed);
    }
    unique.join(PERSISTENCE_SEPARATOR)
}

/// CRUD operations for persisted agents.
#[derive(Clone, Debug)]
pub struct AgentRepository {
    pool: SqlitePool,
}

impl AgentRepository {
    /// Create a new agent repository from a shared pool.
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Insert a new agent row.
    pub async fn create(&self, agent: &AgentRecord) -> Result<(), TeamserverError> {
        self.create_with_listener(agent, "null").await
    }

    /// Insert a new agent row with the listener that accepted the session.
    pub async fn create_with_listener(
        &self,
        agent: &AgentRecord,
        listener_name: &str,
    ) -> Result<(), TeamserverError> {
        self.create_full(agent, listener_name, false).await
    }

    /// Insert a new agent row with all transport parameters.
    ///
    /// `seq_protected` records whether the agent negotiated callback sequence-number
    /// replay protection (via the `INIT_EXT_SEQ_PROTECTED` extension flag) and is
    /// persisted atomically with the agent row.
    pub async fn create_full(
        &self,
        agent: &AgentRecord,
        listener_name: &str,
        seq_protected: bool,
    ) -> Result<(), TeamserverError> {
        let mut transaction = self.pool.begin().await?;
        insert_agent_row(&mut *transaction, agent, listener_name, seq_protected).await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Update an existing agent row.
    pub async fn update(&self, agent: &AgentRecord) -> Result<(), TeamserverError> {
        self.update_with_listener(agent, "null").await
    }

    /// Update an existing agent row and the listener that accepted the session.
    pub async fn update_with_listener(
        &self,
        agent: &AgentRecord,
        listener_name: &str,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query(
            r#"
            UPDATE ts_agents SET
                active = ?, reason = ?, note = ?,
                hostname = ?, username = ?,
                domain_name = ?, external_ip = ?, internal_ip = ?, process_name = ?, process_path = ?,
                base_address = ?, process_pid = ?, process_tid = ?, process_ppid = ?,
                process_arch = ?, elevated = ?, os_version = ?, os_build = ?, os_arch = ?, listener_name = ?, sleep_delay = ?,
                sleep_jitter = ?, kill_date = ?, working_hours = ?, first_call_in = ?,
                last_call_in = ?, archon_magic = ?
            WHERE agent_id = ?
            "#,
        )
        .bind(super::bool_to_i64(agent.active))
        .bind(&agent.reason)
        .bind(&agent.note)
        .bind(&agent.hostname)
        .bind(&agent.username)
        .bind(&agent.domain_name)
        .bind(&agent.external_ip)
        .bind(&agent.internal_ip)
        .bind(&agent.process_name)
        .bind(&agent.process_path)
        .bind(super::i64_from_u64("base_address", agent.base_address)?)
        .bind(i64::from(agent.process_pid))
        .bind(i64::from(agent.process_tid))
        .bind(i64::from(agent.process_ppid))
        .bind(&agent.process_arch)
        .bind(super::bool_to_i64(agent.elevated))
        .bind(&agent.os_version)
        .bind(i64::from(agent.os_build))
        .bind(&agent.os_arch)
        .bind(listener_name)
        .bind(i64::from(agent.sleep_delay))
        .bind(i64::from(agent.sleep_jitter))
        .bind(agent.kill_date)
        .bind(agent.working_hours.map(i64::from))
        .bind(&agent.first_call_in)
        .bind(&agent.last_call_in)
        .bind(agent.archon_magic.map(i64::from))
        .bind(i64::from(agent.agent_id))
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id: agent.agent_id });
        }

        Ok(())
    }

    /// Update an existing agent row on re-registration, resetting the last-seen sequence
    /// number to 0 and refreshing all runtime metadata.  Preserves the original
    /// `first_call_in` and the operator-authored `note`.
    ///
    /// `seq_protected` captures whether the agent negotiated callback sequence-number
    /// replay protection (`INIT_EXT_SEQ_PROTECTED`) on the fresh session and is persisted
    /// atomically with the rest of the re-registration update.
    pub async fn reregister_full(
        &self,
        agent: &AgentRecord,
        listener_name: &str,
        seq_protected: bool,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query(
            r#"
            UPDATE ts_agents SET
                active = 1, reason = '', last_seen_seq = 0,
                seq_protected = ?,
                hostname = ?, username = ?, domain_name = ?,
                external_ip = ?, internal_ip = ?, process_name = ?, process_path = ?,
                base_address = ?, process_pid = ?, process_tid = ?, process_ppid = ?,
                process_arch = ?, elevated = ?, os_version = ?, os_build = ?, os_arch = ?,
                listener_name = ?, sleep_delay = ?, sleep_jitter = ?, kill_date = ?,
                working_hours = ?, last_call_in = ?, archon_magic = ?
            WHERE agent_id = ?
            "#,
        )
        .bind(super::bool_to_i64(seq_protected))
        .bind(&agent.hostname)
        .bind(&agent.username)
        .bind(&agent.domain_name)
        .bind(&agent.external_ip)
        .bind(&agent.internal_ip)
        .bind(&agent.process_name)
        .bind(&agent.process_path)
        .bind(super::i64_from_u64("base_address", agent.base_address)?)
        .bind(i64::from(agent.process_pid))
        .bind(i64::from(agent.process_tid))
        .bind(i64::from(agent.process_ppid))
        .bind(&agent.process_arch)
        .bind(super::bool_to_i64(agent.elevated))
        .bind(&agent.os_version)
        .bind(i64::from(agent.os_build))
        .bind(&agent.os_arch)
        .bind(listener_name)
        .bind(i64::from(agent.sleep_delay))
        .bind(i64::from(agent.sleep_jitter))
        .bind(agent.kill_date)
        .bind(agent.working_hours.map(i64::from))
        .bind(&agent.last_call_in)
        .bind(agent.archon_magic.map(i64::from))
        .bind(i64::from(agent.agent_id))
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id: agent.agent_id });
        }

        Ok(())
    }

    /// Fetch a single agent by identifier.
    pub async fn get(&self, agent_id: u32) -> Result<Option<AgentRecord>, TeamserverError> {
        let row = sqlx::query_as::<_, AgentRow>("SELECT * FROM ts_agents WHERE agent_id = ?")
            .bind(i64::from(agent_id))
            .fetch_optional(&self.pool)
            .await?;

        row.as_ref().map(row_to_agent_record).transpose()
    }

    /// Return all persisted agents.
    pub async fn list(&self) -> Result<Vec<AgentRecord>, TeamserverError> {
        let rows = sqlx::query_as::<_, AgentRow>("SELECT * FROM ts_agents ORDER BY agent_id")
            .fetch_all(&self.pool)
            .await?;

        rows.iter().map(row_to_agent_record).collect()
    }

    /// Return only agents still marked active.
    pub async fn list_active(&self) -> Result<Vec<AgentRecord>, TeamserverError> {
        let rows = sqlx::query_as::<_, AgentRow>(
            "SELECT * FROM ts_agents WHERE active = 1 ORDER BY agent_id",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.iter().map(row_to_agent_record).collect()
    }

    /// Check whether an agent row exists.
    pub async fn exists(&self, agent_id: u32) -> Result<bool, TeamserverError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ts_agents WHERE agent_id = ?")
            .bind(i64::from(agent_id))
            .fetch_one(&self.pool)
            .await?;

        Ok(count > 0)
    }

    /// Update the active flag and reason for an agent.
    pub async fn set_status(
        &self,
        agent_id: u32,
        active: bool,
        reason: &str,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query("UPDATE ts_agents SET active = ?, reason = ? WHERE agent_id = ?")
            .bind(super::bool_to_i64(active))
            .bind(reason)
            .bind(i64::from(agent_id))
            .execute(&self.pool)
            .await?;

        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }

        Ok(())
    }

    /// 更新代理的在线状态、原因与最后一次回连时间。
    ///
    /// 与 [`Self::set_status`] 的差别是一次性写入 `last_call_in`，
    /// 供停机路径在会话结束的瞬间定格回连时间，避免前端时间列显示空值。
    pub async fn set_status_with_last_call_in(
        &self,
        agent_id: u32,
        active: bool,
        reason: &str,
        last_call_in: &str,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_agents SET active = ?, reason = ?, last_call_in = ? WHERE agent_id = ?",
        )
        .bind(super::bool_to_i64(active))
        .bind(reason)
        .bind(last_call_in)
        .bind(i64::from(agent_id))
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }

        Ok(())
    }

    /// Delete an agent row.
    pub async fn delete(&self, agent_id: u32) -> Result<(), TeamserverError> {
        sqlx::query("DELETE FROM ts_agents WHERE agent_id = ?")
            .bind(i64::from(agent_id))
            .execute(&self.pool)
            .await?;

        Ok(())
    }

    /// Update the operator-authored note for an agent.
    pub async fn set_note(&self, agent_id: u32, note: &str) -> Result<(), TeamserverError> {
        let result = sqlx::query("UPDATE ts_agents SET note = ? WHERE agent_id = ?")
            .bind(note)
            .bind(i64::from(agent_id))
            .execute(&self.pool)
            .await?;

        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }

        Ok(())
    }

    /// Fetch a single persisted agent plus its transport state.
    pub async fn get_persisted(
        &self,
        agent_id: u32,
    ) -> Result<Option<PersistedAgent>, TeamserverError> {
        let row = sqlx::query_as::<_, AgentRow>("SELECT * FROM ts_agents WHERE agent_id = ?")
            .bind(i64::from(agent_id))
            .fetch_optional(&self.pool)
            .await?;

        row.map(row_to_persisted_agent).transpose()
    }

    /// Return all persisted agents plus transport state.
    pub async fn list_persisted(&self) -> Result<Vec<PersistedAgent>, TeamserverError> {
        let rows = sqlx::query_as::<_, AgentRow>("SELECT * FROM ts_agents ORDER BY agent_id")
            .fetch_all(&self.pool)
            .await?;

        rows.into_iter().map(row_to_persisted_agent).collect()
    }

    /// Persist the last accepted callback sequence number for an agent.
    pub async fn set_last_seen_seq(
        &self,
        agent_id: u32,
        last_seen_seq: u64,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query("UPDATE ts_agents SET last_seen_seq = ? WHERE agent_id = ?")
            .bind(super::i64_from_u64("last_seen_seq", last_seen_seq)?)
            .bind(i64::from(agent_id))
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }
        Ok(())
    }

    /// Persist the replay lockout state for an agent.
    ///
    /// `attempt_count` is the new consecutive-replay counter value and
    /// `lockout_until` is the Unix timestamp (seconds) when the lockout expires,
    /// or `None` to clear the lockout.
    pub async fn set_replay_lockout(
        &self,
        agent_id: u32,
        attempt_count: u32,
        lockout_until: Option<i64>,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_agents SET replay_attempt_count = ?, replay_lockout_until = ? \
             WHERE agent_id = ?",
        )
        .bind(i64::from(attempt_count))
        .bind(lockout_until)
        .bind(i64::from(agent_id))
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }
        Ok(())
    }

    /// 更新某个 agent 已确认生效的持久化方式列表。
    pub async fn set_persistence(
        &self,
        agent_id: u32,
        methods: &[String],
    ) -> Result<(), TeamserverError> {
        let encoded = encode_persistence_column(methods);
        let result = sqlx::query("UPDATE ts_agents SET persistence = ? WHERE agent_id = ?")
            .bind(encoded)
            .bind(i64::from(agent_id))
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }
        Ok(())
    }

    /// Persist the seq-protected flag for an agent.
    ///
    /// Production code paths persist `seq_protected` atomically via [`Self::create_full`]
    /// and [`Self::reregister_full`]; this stand-alone update is retained as a test helper.
    pub async fn set_seq_protected(
        &self,
        agent_id: u32,
        seq_protected: bool,
    ) -> Result<(), TeamserverError> {
        let result = sqlx::query("UPDATE ts_agents SET seq_protected = ? WHERE agent_id = ?")
            .bind(super::bool_to_i64(seq_protected))
            .bind(i64::from(agent_id))
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(TeamserverError::AgentNotFound { agent_id });
        }
        Ok(())
    }
}

pub(super) async fn insert_agent_row(
    executor: impl sqlx::Executor<'_, Database = Sqlite>,
    agent: &AgentRecord,
    listener_name: &str,
    seq_protected: bool,
) -> Result<(), TeamserverError> {
    sqlx::query(
        r#"
        INSERT INTO ts_agents (
            agent_id, active, reason, note,
            hostname, username, domain_name,
            external_ip, internal_ip, process_name, process_path, base_address, process_pid, process_tid,
            process_ppid, process_arch, elevated, os_version, os_build, os_arch, listener_name, sleep_delay,
            sleep_jitter, kill_date, working_hours, first_call_in, last_call_in, last_seen_seq, seq_protected,
            archon_magic
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(i64::from(agent.agent_id))
    .bind(super::bool_to_i64(agent.active))
    .bind(&agent.reason)
    .bind(&agent.note)
    .bind(&agent.hostname)
    .bind(&agent.username)
    .bind(&agent.domain_name)
    .bind(&agent.external_ip)
    .bind(&agent.internal_ip)
    .bind(&agent.process_name)
    .bind(&agent.process_path)
    .bind(super::i64_from_u64("base_address", agent.base_address)?)
    .bind(i64::from(agent.process_pid))
    .bind(i64::from(agent.process_tid))
    .bind(i64::from(agent.process_ppid))
    .bind(&agent.process_arch)
    .bind(super::bool_to_i64(agent.elevated))
    .bind(&agent.os_version)
    .bind(i64::from(agent.os_build))
    .bind(&agent.os_arch)
    .bind(listener_name)
    .bind(i64::from(agent.sleep_delay))
    .bind(i64::from(agent.sleep_jitter))
    .bind(agent.kill_date)
    .bind(agent.working_hours.map(i64::from))
    .bind(&agent.first_call_in)
    .bind(&agent.last_call_in)
    .bind(0_i64) // last_seen_seq starts at 0
    .bind(super::bool_to_i64(seq_protected))
    .bind(agent.archon_magic.map(i64::from))
    .execute(executor)
    .await?;

    Ok(())
}
