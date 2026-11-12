//! AI run 的 SQLite 持久化（M3 `.18`）。
//!
//! 表结构与迁移 `20261028110000_ai_runs.sql` 一一对应：
//! - `ts_ai_runs`：一次 run 的一行摘要，重启后按状态决定恢复方式；
//! - `ts_ai_run_events`：事件环，按 `(run_id, seq)` 去重，供 SSE 补拉；
//! - `ts_ai_pending`：待确认批次，重启后仍能展示给操作员复核；
//! - `ts_ai_tool_calls`：工具调用幂等表，先占位后回填，崩溃恢复据此判定
//!   “可能已执行”的写操作。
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

/// 待审批批次连同所属 run 的摘要，供 `ai approvals` 列表直接渲染。
#[derive(Debug, Clone)]
pub struct PendingListRecord {
    /// 所属 run。
    pub run_id: String,
    /// 发起操作员。
    pub operator: String,
    /// 原始指令，帮助操作员判断这批动作属于哪次任务。
    pub instruction: String,
    /// run 创建时间（Unix 毫秒），仅用于排序。
    pub created_at_ms: u64,
    /// 待审批批次本体。
    pub pending: PendingRecord,
}
/// 工具调用在幂等表里的状态。
///
/// 状态只由服务端写入；`unknown` 专指“进程在占位与回填之间退出”，
/// 这类调用可能已经产生副作用，恢复时必须人工复核，不能自动重放。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallStatus {
    /// 已占位，尚未开始执行。
    Pending,
    /// 已开始执行，尚未回填结果。
    Running,
    /// 执行成功并已缓存结果；再次遇到同一调用直接复用。
    Completed,
    /// 工具返回失败；允许同参数重试。
    Failed,
    /// 进程崩溃或语义冲突导致结果未知；必须人工确认。
    Unknown,
    /// 操作员已放弃该调用；不再执行。
    Abandoned,
}

impl ToolCallStatus {
    /// 数据库编码；取值与迁移文件注释一致。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Abandoned => "abandoned",
        }
    }

    /// 解析数据库编码；未知编码返回 `None`，调用方按 unknown 处理。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            "abandoned" => Some(Self::Abandoned),
            _ => None,
        }
    }
}

/// 一次工具调用的持久化记录。
#[derive(Debug, Clone)]
pub struct ToolCallRecord {
    /// 所属 run。
    pub run_id: String,
    /// 模型给出的调用 ID。
    pub call_id: String,
    /// 发起操作员。
    pub operator: String,
    /// 工具名。
    pub tool: String,
    /// 参数规范化后的 SHA-256 十六进制串。
    pub args_hash: String,
    /// 当前状态。
    pub status: ToolCallStatus,
    /// 成功结果（工具结果 content JSON）。
    pub result_json: Option<String>,
    /// 失败结果（code/message JSON）。
    pub error_json: Option<String>,
    /// 占位时间（Unix 毫秒）。
    pub started_at_ms: u64,
    /// 完成时间；`None` 表示未回填。
    pub finished_at_ms: Option<u64>,
}

/// 占位结果：调用方据此决定执行、复用还是要求人工确认。
#[derive(Debug, Clone)]
pub enum ToolCallClaim {
    /// 首次执行或失败后重试，可以正常调用工具。
    Fresh,
    /// 之前已成功执行；直接复用缓存结果，不重跑。
    Completed(ToolCallRecord),
    /// 状态未知、被放弃或参数与记录冲突；必须人工确认。
    NeedsManualConfirmation(ToolCallRecord),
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

    /// 列出某操作员当前仍在等待审批的批次，按 run 创建时间倒序。
    ///
    /// 只认 `ts_ai_runs.status = 'awaiting_approval'` 且未过期的行：
    /// 进程重启后 `suspend_interrupted` 不改 `ts_ai_pending`，靠状态过滤排除孤儿。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn list_pending(
        &self,
        operator: &str,
        now_secs: u64,
    ) -> Result<Vec<PendingListRecord>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT p.run_id, p.token, p.calls_json, p.risk, p.expires_at_secs,
                    r.operator, r.instruction, r.created_at_ms
             FROM ts_ai_pending p
             JOIN ts_ai_runs r ON r.run_id = p.run_id
             WHERE r.operator = ? AND r.status = 'awaiting_approval' AND p.expires_at_secs > ?
             ORDER BY r.created_at_ms DESC",
        )
        .bind(operator)
        .bind(i64::try_from(now_secs).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await?;

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(PendingListRecord {
                run_id: row.try_get("run_id")?,
                operator: row.try_get("operator")?,
                instruction: row.try_get("instruction")?,
                created_at_ms: row.try_get::<i64, _>("created_at_ms")?.max(0) as u64,
                pending: PendingRecord {
                    token: row.try_get("token")?,
                    calls_json: row.try_get("calls_json")?,
                    risk: row.try_get("risk")?,
                    expires_at_secs: row.try_get::<i64, _>("expires_at_secs")?.max(0) as u64,
                },
            });
        }
        Ok(records)
    }
    /// 占位一次工具调用，并返回后续处理方式。
    ///
    /// 语义：
    /// - 首次出现（或上次 `failed`）→ `Fresh`；
    /// - 上次 `completed` 且参数哈希一致 → `Completed`，直接复用结果；
    /// - `pending` / `running` / `unknown` / `abandoned` 或参数哈希冲突
    ///   → `NeedsManualConfirmation`，绝不自动重放写操作。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn claim_tool_call(
        &self,
        record: &ToolCallRecord,
    ) -> Result<ToolCallClaim, sqlx::Error> {
        // 先占位：INSERT OR IGNORE 让并发同 ID 调用只有一个赢家。
        // 真正插入成功的调用就是首次执行，直接放行；没插入成功说明已有记录，
        // 再按既有状态决定复用还是转人工。
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO ts_ai_tool_calls (
                 run_id, call_id, operator, tool, args_hash, status, started_at_ms
             ) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&record.run_id)
        .bind(&record.call_id)
        .bind(&record.operator)
        .bind(&record.tool)
        .bind(&record.args_hash)
        .bind(record.status.as_str())
        .bind(i64::try_from(record.started_at_ms).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1;
        if inserted {
            return Ok(ToolCallClaim::Fresh);
        }

        let existing = self
            .load_tool_call(&record.run_id, &record.call_id)
            .await?
            .ok_or_else(|| sqlx::Error::RowNotFound)?;

        match existing.status {
            ToolCallStatus::Completed if existing.args_hash == record.args_hash => {
                Ok(ToolCallClaim::Completed(existing))
            }
            ToolCallStatus::Completed | ToolCallStatus::Unknown | ToolCallStatus::Abandoned => {
                Ok(ToolCallClaim::NeedsManualConfirmation(existing))
            }
            // 既有记录仍处于进行中：说明上一次执行没有回填结果，
            // 无论参数是否一致都不能自动重放。
            ToolCallStatus::Pending | ToolCallStatus::Running => {
                Ok(ToolCallClaim::NeedsManualConfirmation(existing))
            }
            ToolCallStatus::Failed if existing.args_hash == record.args_hash => {
                // 明确失败且参数一致：允许重试，把状态改回 running。
                sqlx::query(
                    "UPDATE ts_ai_tool_calls
                     SET status = 'running', started_at_ms = ?, finished_at_ms = NULL,
                         result_json = NULL, error_json = NULL
                     WHERE run_id = ? AND call_id = ?",
                )
                .bind(i64::try_from(record.started_at_ms).unwrap_or(i64::MAX))
                .bind(&record.run_id)
                .bind(&record.call_id)
                .execute(&self.pool)
                .await?;
                Ok(ToolCallClaim::Fresh)
            }
            ToolCallStatus::Failed => Ok(ToolCallClaim::NeedsManualConfirmation(existing)),
        }
    }

    /// 执行开始前把状态推进到 `running`。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn mark_tool_call_running(
        &self,
        run_id: &str,
        call_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE ts_ai_tool_calls SET status = 'running' WHERE run_id = ? AND call_id = ?",
        )
        .bind(run_id)
        .bind(call_id)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// 回填执行结果；成功与失败都落库，保证下次能复用或判定。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn finish_tool_call(
        &self,
        run_id: &str,
        call_id: &str,
        ok: bool,
        payload_json: &str,
        now_ms: u64,
    ) -> Result<(), sqlx::Error> {
        let (status, result, error) = if ok {
            (ToolCallStatus::Completed, Some(payload_json), None)
        } else {
            (ToolCallStatus::Failed, None, Some(payload_json))
        };
        sqlx::query(
            "UPDATE ts_ai_tool_calls
             SET status = ?, result_json = ?, error_json = ?, finished_at_ms = ?
             WHERE run_id = ? AND call_id = ?",
        )
        .bind(status.as_str())
        .bind(result)
        .bind(error)
        .bind(i64::try_from(now_ms).unwrap_or(i64::MAX))
        .bind(run_id)
        .bind(call_id)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// 读取单条工具调用记录。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn load_tool_call(
        &self,
        run_id: &str,
        call_id: &str,
    ) -> Result<Option<ToolCallRecord>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT run_id, call_id, operator, tool, args_hash, status,
                    result_json, error_json, started_at_ms, finished_at_ms
             FROM ts_ai_tool_calls WHERE run_id = ? AND call_id = ?",
        )
        .bind(run_id)
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| {
            let raw_status: String = row.get("status");
            ToolCallRecord {
                run_id: row.get("run_id"),
                call_id: row.get("call_id"),
                operator: row.get("operator"),
                tool: row.get("tool"),
                args_hash: row.get("args_hash"),
                // 未知编码按 unknown 处理：宁可人工确认，也不自动重放。
                status: ToolCallStatus::parse(&raw_status).unwrap_or(ToolCallStatus::Unknown),
                result_json: row.get("result_json"),
                error_json: row.get("error_json"),
                started_at_ms: row.get::<i64, _>("started_at_ms").max(0) as u64,
                finished_at_ms: row
                    .get::<Option<i64>, _>("finished_at_ms")
                    .map(|value| value.max(0) as u64),
            }
        }))
    }

    /// 列出某次 run 中需要人工处理的调用（unknown / pending / running / abandoned）。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn load_unresolved_tool_calls(
        &self,
        run_id: &str,
    ) -> Result<Vec<ToolCallRecord>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT call_id FROM ts_ai_tool_calls
             WHERE run_id = ? AND status IN ('pending', 'running', 'unknown', 'abandoned')
             ORDER BY started_at_ms ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;
        let mut calls = Vec::with_capacity(rows.len());
        for row in rows {
            let call_id: String = row.get("call_id");
            if let Some(record) = self.load_tool_call(run_id, &call_id).await? {
                calls.push(record);
            }
        }
        Ok(calls)
    }

    /// 启动扫描：把未回填的调用标成 `unknown`，返回受影响行数。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn mark_interrupted_tool_calls_unknown(&self) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            "UPDATE ts_ai_tool_calls SET status = 'unknown'
             WHERE status IN ('pending', 'running')",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 操作员人工处置一条未知调用：`retry=false` 标记放弃，`true` 删除记录以便重试。
    ///
    /// # Errors
    ///
    /// 数据库不可用时返回 SQLx 错误。
    pub async fn resolve_tool_call(
        &self,
        run_id: &str,
        call_id: &str,
        retry: bool,
    ) -> Result<bool, sqlx::Error> {
        if retry {
            let result =
                sqlx::query("DELETE FROM ts_ai_tool_calls WHERE run_id = ? AND call_id = ?")
                    .bind(run_id)
                    .bind(call_id)
                    .execute(&self.pool)
                    .await?;
            Ok(result.rows_affected() > 0)
        } else {
            let result = sqlx::query(
                "UPDATE ts_ai_tool_calls SET status = 'abandoned', finished_at_ms = ?
                 WHERE run_id = ? AND call_id = ?",
            )
            .bind(i64::try_from(super::confirm::now_ms()).unwrap_or(i64::MAX))
            .bind(run_id)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
            Ok(result.rows_affected() > 0)
        }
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

    /// 待审批列表：过期、非待审批、他人 run 都不能出现。
    #[tokio::test]
    async fn list_pending_filters_operator_status_and_expiry() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        let mut fresh = record("fresh", RunStatus::AwaitingApproval);
        fresh.created_at_ms = 3_000;
        let mut stale = record("stale", RunStatus::AwaitingApproval);
        stale.created_at_ms = 2_000;
        let mut running = record("running", RunStatus::Running);
        running.created_at_ms = 1_000;
        let mut other = record("other", RunStatus::AwaitingApproval);
        other.operator = "someone-else".to_owned();
        for row in [&fresh, &stale, &running, &other] {
            store.save_run(row).await.expect("写入应成功");
        }

        for (run_id, token, expires) in [
            ("fresh", "t-fresh", 100_u64),
            ("stale", "t-stale", 10),
            ("running", "t-running", 100),
            ("other", "t-other", 100),
        ] {
            let pending = PendingRecord {
                token: token.to_owned(),
                calls_json: "[]".to_owned(),
                risk: "high".to_owned(),
                expires_at_secs: expires,
            };
            store.save_pending(run_id, &pending).await.expect("写入应成功");
        }

        let rows = store.list_pending("tester", 50).await.expect("查询应成功");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].run_id, "fresh");
        assert_eq!(rows[0].pending.token, "t-fresh");
    }

    /// 多条待审批时按 run 创建时间倒序，新任务排在前面。
    #[tokio::test]
    async fn list_pending_orders_by_created_at_desc() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        let mut older = record("older", RunStatus::AwaitingApproval);
        older.created_at_ms = 1_000;
        let mut newer = record("newer", RunStatus::AwaitingApproval);
        newer.created_at_ms = 5_000;
        store.save_run(&older).await.expect("写入应成功");
        store.save_run(&newer).await.expect("写入应成功");
        for (run_id, token) in [("older", "t-old"), ("newer", "t-new")] {
            let pending = PendingRecord {
                token: token.to_owned(),
                calls_json: "[]".to_owned(),
                risk: "high".to_owned(),
                expires_at_secs: 100,
            };
            store.save_pending(run_id, &pending).await.expect("写入应成功");
        }

        let rows = store.list_pending("tester", 50).await.expect("查询应成功");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].run_id, "newer");
        assert_eq!(rows[1].run_id, "older");
    }
    /// 构造一条工具调用记录，默认 pending。
    fn tool_call(call_id: &str, args_hash: &str) -> ToolCallRecord {
        ToolCallRecord {
            run_id: "run-1".to_owned(),
            call_id: call_id.to_owned(),
            operator: "tester".to_owned(),
            tool: "agent_kill".to_owned(),
            args_hash: args_hash.to_owned(),
            status: ToolCallStatus::Pending,
            result_json: None,
            error_json: None,
            started_at_ms: 1_000,
            finished_at_ms: None,
        }
    }

    /// 幂等语义：首次放行、成功后复用、参数冲突转人工。
    #[tokio::test]
    async fn tool_call_claim_reuses_completed_and_flags_conflict() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        let call = tool_call("call-1", "hash-a");
        assert!(matches!(
            store.claim_tool_call(&call).await.expect("占位应成功"),
            ToolCallClaim::Fresh
        ));

        // 尚未回填就再次占位：结果未知，必须人工确认。
        assert!(matches!(
            store.claim_tool_call(&call).await.expect("占位应成功"),
            ToolCallClaim::NeedsManualConfirmation(_)
        ));

        store
            .finish_tool_call("run-1", "call-1", true, r#"{"content":[]}"#, 2_000)
            .await
            .expect("回填应成功");

        // 参数一致：直接复用缓存结果。
        match store.claim_tool_call(&call).await.expect("占位应成功") {
            ToolCallClaim::Completed(record) => {
                assert_eq!(record.result_json.as_deref(), Some(r#"{"content":[]}"#));
                assert_eq!(record.finished_at_ms, Some(2_000));
            }
            other => panic!("应复用已完成结果，实际 {other:?}"),
        }

        // 同一 call_id 换参数：不能复用旧结果。
        let conflict = tool_call("call-1", "hash-b");
        assert!(matches!(
            store.claim_tool_call(&conflict).await.expect("占位应成功"),
            ToolCallClaim::NeedsManualConfirmation(_)
        ));
    }

    /// 崩溃注入：占位后不回填，重启扫描必须把 pending/running 标成 unknown。
    #[tokio::test]
    async fn crash_between_claim_and_finish_becomes_unknown() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        store.claim_tool_call(&tool_call("before", "h")).await.expect("占位应成功");
        store.claim_tool_call(&tool_call("during", "h")).await.expect("占位应成功");
        store.mark_tool_call_running("run-1", "during").await.expect("推进应成功");

        let changed = store.mark_interrupted_tool_calls_unknown().await.expect("扫描应成功");
        assert_eq!(changed, 2);

        let unresolved = store.load_unresolved_tool_calls("run-1").await.expect("读取应成功");
        assert_eq!(unresolved.len(), 2);
        assert!(unresolved.iter().all(|call| call.status == ToolCallStatus::Unknown));

        // 人工重试：删除记录后重新占位可用；放弃：状态变 abandoned。
        assert!(store.resolve_tool_call("run-1", "before", true).await.expect("重试应成功"));
        assert!(matches!(
            store.claim_tool_call(&tool_call("before", "h")).await.expect("占位应成功"),
            ToolCallClaim::Fresh
        ));
        assert!(store.resolve_tool_call("run-1", "during", false).await.expect("放弃应成功"));
        let during =
            store.load_tool_call("run-1", "during").await.expect("读取应成功").expect("记录应存在");
        assert_eq!(during.status, ToolCallStatus::Abandoned);
    }

    /// 失败且参数一致时允许重试，重试后回到 running。
    #[tokio::test]
    async fn failed_call_can_retry_with_same_args() {
        let database = Database::connect_in_memory().await.expect("内存库应可初始化");
        let store = RunStore::new(database.pool().clone());

        let call = tool_call("call-1", "hash-a");
        store.claim_tool_call(&call).await.expect("占位应成功");
        store
            .finish_tool_call("run-1", "call-1", false, r#"{"code":"x"}"#, 2_000)
            .await
            .expect("回填应成功");

        assert!(matches!(
            store.claim_tool_call(&call).await.expect("占位应成功"),
            ToolCallClaim::Fresh
        ));
        let record =
            store.load_tool_call("run-1", "call-1").await.expect("读取应成功").expect("记录应存在");
        assert_eq!(record.status, ToolCallStatus::Running);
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
