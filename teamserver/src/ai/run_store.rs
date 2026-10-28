//! AI run 的 SQLite 持久化（M3 `.18`）。
//!
//! 表结构与迁移 `20261028110000_ai_runs.sql` 一一对应：
//! - `ts_ai_runs`：一次 run 的一行摘要，重启后按状态决定恢复方式；
//! - `ts_ai_run_events`：事件环，按 `(run_id, seq)` 去重，供 SSE 补拉；
//! - `ts_ai_pending`：待确认批次，重启后仍能展示给操作员复核。
//!
//! 所有写入失败只返回错误、不 panic：调用方按“持久化是增强项”处理，
//! 内存中的 run 仍然可以继续，日志里能看到真实原因。

use sqlx::Row;
use sqlx::SqlitePool;
use tracing::warn;

use super::state_machine::RunStatus;

/// 一次 run 的持久化摘要。
#[derive(Debug, Clone)]
pub struct RunRecord {
    /// run 唯一 ID。
    pub run_id: String,
    /// 发起操作员。
    pub operator: String,
    /// 会话 ID。
    pub session_id: String,
    /// 原始指令。
    pub instruction: String,
    /// 供应商 ID。
    pub provider: String,
    /// 模型名。
    pub model: String,
    /// 当前状态。
    pub status: RunStatus,
    /// 最终文本。
    pub output: String,
    /// 失败原因。
    pub error: Option<String>,
    /// 停止原因编码（`StopReason::as_str`）。
    pub stop_reason: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at_ms: u64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_ms: u64,
    /// 心跳时间（Unix 毫秒）。
    pub heartbeat_at_ms: u64,
}

/// 一条持久化事件。
#[derive(Debug, Clone)]
pub struct RunEventRecord {
    /// 单调递增序号。
    pub seq: u64,
    /// `RunEventBody` 的 JSON 编码。
    pub body_json: String,
}

/// 待确认批次的持久化形态。
#[derive(Debug, Clone)]
pub struct PendingRecord {
    /// 一次性批量确认令牌。
    pub token: String,
    /// 批次内调用列表的 JSON 编码（工具名、参数、摘要）。
    pub calls_json: String,
    /// 风险等级编码。
    pub risk: String,
    /// 过期时间（Unix 秒）。
    pub expires_at_secs: u64,
}

/// run 持久化入口；内部只持有连接池，可安全跨任务克隆。
#[derive(Debug, Clone)]
pub struct RunStore {
    /// teamserver 的共享 SQLite 连接池。
    pool: SqlitePool,
}

impl RunStore {
    /// 用现有连接池构造；迁移由 [`crate::database::Database`] 统一执行。
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 插入或覆盖一行 run 摘要。
    ///
    /// 使用 upsert 而不是先查后写：事件路径与终态路径可能并发落库，
    /// 单条语句在 SQLite 里是原子的，不需要额外事务。
    ///
    /// # Errors
    ///
    /// 数据库不可用或约束冲突时返回 SQLx 错误。
    pub async fn save_run(&self, record: &RunRecord) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO ts_ai_runs (
                 run_id, operator, session_id, instruction, provider, model, status,
                 output, error, stop_reason, created_at_ms, updated_at_ms, heartbeat_at_ms
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(run_id) DO UPDATE SET
                 status = excluded.status,
                 output = excluded.output,
                 error = excluded.error,
                 stop_reason = excluded.stop_reason,
                 updated_at_ms = excluded.updated_at_ms,
                 heartbeat_at_ms = excluded.heartbeat_at_ms",
        )
        .bind(&record.run_id)
        .bind(&record.operator)
        .bind(&record.session_id)
        .bind(&record.instruction)
        .bind(&record.provider)
        .bind(&record.model)
        .bind(record.status.as_str())
        .bind(&record.output)
        .bind(record.error.as_deref())
        .bind(record.stop_reason.as_deref())
        .bind(i64::try_from(record.created_at_ms).unwrap_or(i64::MAX))
        .bind(i64::try_from(record.updated_at_ms).unwrap_or(i64::MAX))
        .bind(i64::try_from(record.heartbeat_at_ms).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// 追加一条事件；同一 `(run_id, seq)` 重复写入时忽略，保证重放幂等。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn append_event(
        &self,
        run_id: &str,
        seq: u64,
        body_json: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT OR IGNORE INTO ts_ai_run_events (run_id, seq, body_json) VALUES (?, ?, ?)",
        )
        .bind(run_id)
        .bind(i64::try_from(seq).unwrap_or(i64::MAX))
        .bind(body_json)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// 写入或覆盖待确认批次。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn save_pending(
        &self,
        run_id: &str,
        pending: &PendingRecord,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO ts_ai_pending (run_id, token, calls_json, risk, expires_at_secs)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(run_id) DO UPDATE SET
                 token = excluded.token,
                 calls_json = excluded.calls_json,
                 risk = excluded.risk,
                 expires_at_secs = excluded.expires_at_secs",
        )
        .bind(run_id)
        .bind(&pending.token)
        .bind(&pending.calls_json)
        .bind(&pending.risk)
        .bind(i64::try_from(pending.expires_at_secs).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// 清除待确认批次（已决定、已过期或 run 结束）。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn clear_pending(&self, run_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM ts_ai_pending WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    /// 读取一行 run 摘要；不存在返回 `None`。
    ///
    /// 状态字段无法解析时按 `Suspended` 处理并写 warn：宁可让操作员手动接管，
    /// 也不能把未知状态当成“可自动继续”而重放写操作。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn load_run(&self, run_id: &str) -> Result<Option<RunRecord>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT run_id, operator, session_id, instruction, provider, model, status,
                    output, error, stop_reason, created_at_ms, updated_at_ms, heartbeat_at_ms
             FROM ts_ai_runs WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };

        let raw_status: String = row.try_get("status")?;
        let status = RunStatus::parse(&raw_status).unwrap_or_else(|| {
            warn!(run_id, status = %raw_status, "未知的 run 状态，按 suspended 处理");
            RunStatus::Suspended
        });

        Ok(Some(RunRecord {
            run_id: row.try_get("run_id")?,
            operator: row.try_get("operator")?,
            session_id: row.try_get("session_id")?,
            instruction: row.try_get("instruction")?,
            provider: row.try_get("provider")?,
            model: row.try_get("model")?,
            status,
            output: row.try_get("output")?,
            error: row.try_get("error")?,
            stop_reason: row.try_get("stop_reason")?,
            created_at_ms: row.try_get::<i64, _>("created_at_ms")?.max(0) as u64,
            updated_at_ms: row.try_get::<i64, _>("updated_at_ms")?.max(0) as u64,
            heartbeat_at_ms: row.try_get::<i64, _>("heartbeat_at_ms")?.max(0) as u64,
        }))
    }

    /// 读取事件；`after` 为 `None` 时返回全部，否则只返回序号更大的。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn load_events(
        &self,
        run_id: &str,
        after: Option<u64>,
    ) -> Result<Vec<RunEventRecord>, sqlx::Error> {
        let after = after.map_or(0, |seq| i64::try_from(seq).unwrap_or(i64::MAX));
        let rows = sqlx::query(
            "SELECT seq, body_json FROM ts_ai_run_events
             WHERE run_id = ? AND seq > ? ORDER BY seq ASC",
        )
        .bind(run_id)
        .bind(after)
        .fetch_all(&self.pool)
        .await?;

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            events.push(RunEventRecord {
                seq: row.try_get::<i64, _>("seq")?.max(0) as u64,
                body_json: row.try_get("body_json")?,
            });
        }
        Ok(events)
    }

    /// 读取待确认批次；不存在返回 `None`。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn load_pending(&self, run_id: &str) -> Result<Option<PendingRecord>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT token, calls_json, risk, expires_at_secs FROM ts_ai_pending WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(PendingRecord {
            token: row.try_get("token")?,
            calls_json: row.try_get("calls_json")?,
            risk: row.try_get("risk")?,
            expires_at_secs: row.try_get::<i64, _>("expires_at_secs")?.max(0) as u64,
        }))
    }

    /// 列出所有未结束的 run，按更新时间升序。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn load_active_runs(&self) -> Result<Vec<RunRecord>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT run_id FROM ts_ai_runs
             WHERE status IN ('queued', 'running', 'awaiting_approval', 'suspended', 'waiting_confirm')
             ORDER BY updated_at_ms ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let run_id: String = row.try_get("run_id")?;
            match self.load_run(&run_id).await? {
                Some(record) => records.push(record),
                None => warn!(run_id, "扫描未结束 run 时记录已消失"),
            }
        }
        Ok(records)
    }

    /// 启动时把“进程重启前还在跑”的 run 统一标成 `suspended`。
    ///
    /// 只改状态，不重放任何工具调用；继续执行由操作员在 `.20` 的恢复流程里决定。
    ///
    /// # Returns
    ///
    /// 被标记的 run 数量。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn suspend_interrupted(&self, now_ms: u64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            "UPDATE ts_ai_runs
             SET status = 'suspended', updated_at_ms = ?, heartbeat_at_ms = ?
             WHERE status IN ('queued', 'running', 'awaiting_approval', 'waiting_confirm')",
        )
        .bind(i64::try_from(now_ms).unwrap_or(i64::MAX))
        .bind(i64::try_from(now_ms).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    /// 构造一条测试用记录。
    fn record(run_id: &str, status: RunStatus) -> RunRecord {
        RunRecord {
            run_id: run_id.to_owned(),
            operator: "tester".to_owned(),
            session_id: "session-1".to_owned(),
            instruction: "列出会话".to_owned(),
            provider: "default".to_owned(),
            model: "test-model".to_owned(),
            status,
            output: String::new(),
            error: None,
            stop_reason: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            heartbeat_at_ms: 1_000,
        }
    }

    /// 写入后读回，字段与状态必须完整保留。
    #[tokio::test]
    async fn save_and_load_roundtrip() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        let mut row = record("run-1", RunStatus::Running);
        row.error = Some("boom".to_owned());
        row.stop_reason = Some("provider_error".to_owned());
        row.output = "部分输出".to_owned();
        store.save_run(&row).await.expect("写入应成功");

        let loaded = store.load_run("run-1").await.expect("读取应成功").expect("记录应存在");
        assert_eq!(loaded.status, RunStatus::Running);
        assert_eq!(loaded.output, "部分输出");
        assert_eq!(loaded.error.as_deref(), Some("boom"));
        assert_eq!(loaded.stop_reason.as_deref(), Some("provider_error"));
        assert_eq!(loaded.session_id, "session-1");
    }

    /// 事件序号单调，重复写入同一序号不会产生第二行。
    #[tokio::test]
    async fn events_deduplicate_by_seq() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        store.append_event("run-1", 1, r#"{"type":"status"}"#).await.expect("写入应成功");
        store.append_event("run-1", 2, r#"{"type":"text"}"#).await.expect("写入应成功");
        store.append_event("run-1", 2, r#"{"type":"text"}"#).await.expect("重复写入应被忽略");

        let events = store.load_events("run-1", None).await.expect("读取应成功");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].seq, 1);
        assert_eq!(events[1].seq, 2);

        let after = store.load_events("run-1", Some(1)).await.expect("读取应成功");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].seq, 2);
    }

    /// 待确认批次可以写入、读回并清除。
    #[tokio::test]
    async fn pending_roundtrip_and_clear() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        let pending = PendingRecord {
            token: "token".to_owned(),
            calls_json: "[]".to_owned(),
            risk: "high".to_owned(),
            expires_at_secs: 42,
        };
        store.save_pending("run-1", &pending).await.expect("写入应成功");
        let loaded = store.load_pending("run-1").await.expect("读取应成功").expect("应存在");
        assert_eq!(loaded.token, "token");
        assert_eq!(loaded.expires_at_secs, 42);

        store.clear_pending("run-1").await.expect("清除应成功");
        assert!(store.load_pending("run-1").await.expect("读取应成功").is_none());
    }

    /// 重启扫描只动非终态记录，终态必须原样保留。
    #[tokio::test]
    async fn suspend_interrupted_only_touches_active_runs() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        store.save_run(&record("running", RunStatus::Running)).await.expect("写入应成功");
        store.save_run(&record("awaiting", RunStatus::AwaitingApproval)).await.expect("写入应成功");
        store.save_run(&record("done", RunStatus::Completed)).await.expect("写入应成功");

        let changed = store.suspend_interrupted(2_000).await.expect("扫描应成功");
        assert_eq!(changed, 2);

        assert_eq!(
            store.load_run("running").await.expect("读取应成功").expect("应存在").status,
            RunStatus::Suspended
        );
        assert_eq!(
            store.load_run("awaiting").await.expect("读取应成功").expect("应存在").status,
            RunStatus::Suspended
        );
        assert_eq!(
            store.load_run("done").await.expect("读取应成功").expect("应存在").status,
            RunStatus::Completed
        );
    }
}
