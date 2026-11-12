//! 文件传输历史仓储：上传/下载任务的创建、进度与终态落库。
//!
//! 与 `loot` 的区别：`ts_loot` 存的是下载产物本体，本表只存传输过程元数据，
//! 因此可以安全地按任务高频更新进度，而不触碰文件内容。

use sqlx::{FromRow, QueryBuilder, Sqlite, SqlitePool};

use super::TeamserverError;

/// 传输方向：上传或下载。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection {
    /// 本机 → 目标机。
    Upload,
    /// 目标机 → 本机。
    Download,
}

impl TransferDirection {
    /// 数据库存储值。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Download => "download",
        }
    }
}

/// 传输状态机：pending → running → success / failed / cancelled。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferStatus {
    /// 已创建会话/任务，尚未开始传输。
    Pending,
    /// 正在传输。
    Running,
    /// 成功完成。
    Success,
    /// 失败，`error` 字段说明原因。
    Failed,
    /// 操作员主动取消。
    Cancelled,
}

impl TransferStatus {
    /// 数据库存储值。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// 一条传输历史记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferRecord {
    /// 数据库主键；新建时为 None。
    pub id: Option<i64>,
    /// 目标 agent 的数字 id。
    pub agent_id: u32,
    /// `upload` 或 `download`。
    pub direction: String,
    /// 操作员本机路径（上传源文件 / 下载落盘目录）；未知时为空串。
    pub local_path: String,
    /// 目标机远端路径。
    pub remote_path: String,
    /// 文件总字节数；未知时为 None。
    pub size_bytes: Option<i64>,
    /// 已传输字节数，用于进度展示。
    pub transferred_bytes: i64,
    /// 状态字符串，取值见 [`TransferStatus`]。
    pub status: String,
    /// 失败原因；成功时为 None。
    pub error: Option<String>,
    /// 关联的 teamserver task id。
    pub task_id: Option<String>,
    /// 发起操作的操作员 key id。
    pub operator: Option<String>,
    /// 创建时间（UTC RFC 3339）。
    pub created_at: String,
    /// 终态时间（UTC RFC 3339）；未结束时为 None。
    pub finished_at: Option<String>,
}

/// 分页与过滤条件。
#[derive(Clone, Debug, Default)]
pub struct TransferFilter {
    /// 仅返回该 agent 的记录。
    pub agent_id: Option<u32>,
    /// 仅返回该方向（`upload` / `download`）。
    pub direction: Option<String>,
    /// 仅返回该状态。
    pub status: Option<String>,
    /// 最多返回条数；None 时由调用方保证合理上界。
    pub limit: Option<i64>,
    /// 偏移量。
    pub offset: Option<i64>,
}

/// SQLite 行映射，字段顺序与 SELECT 列清单一致。
#[derive(Debug, FromRow)]
struct TransferRow {
    id: i64,
    agent_id: i64,
    direction: String,
    local_path: String,
    remote_path: String,
    size_bytes: Option<i64>,
    transferred_bytes: i64,
    status: String,
    error: Option<String>,
    task_id: Option<String>,
    operator: Option<String>,
    created_at: String,
    finished_at: Option<String>,
}

impl From<TransferRow> for TransferRecord {
    fn from(row: TransferRow) -> Self {
        Self {
            id: Some(row.id),
            agent_id: u32::try_from(row.agent_id).unwrap_or(0),
            direction: row.direction,
            local_path: row.local_path,
            remote_path: row.remote_path,
            size_bytes: row.size_bytes,
            transferred_bytes: row.transferred_bytes,
            status: row.status,
            error: row.error,
            task_id: row.task_id,
            operator: row.operator,
            created_at: row.created_at,
            finished_at: row.finished_at,
        }
    }
}

/// 传输历史 CRUD。
#[derive(Clone, Debug)]
pub struct TransferRepository {
    pool: SqlitePool,
}

/// 所有查询共用的列清单，避免 `SELECT *` 在迁移后错位。
const TRANSFER_COLUMNS: &str = "id, agent_id, direction, local_path, remote_path, size_bytes, \
     transferred_bytes, status, error, task_id, operator, created_at, finished_at";

impl TransferRepository {
    /// 从共享连接池构造仓储。
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 插入一条传输记录，返回主键。
    pub async fn create(&self, record: &TransferRecord) -> Result<i64, TeamserverError> {
        let result = sqlx::query(
            r#"
            INSERT INTO ts_transfers (
                agent_id, direction, local_path, remote_path, size_bytes,
                transferred_bytes, status, error, task_id, operator, created_at, finished_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(i64::from(record.agent_id))
        .bind(&record.direction)
        .bind(&record.local_path)
        .bind(&record.remote_path)
        .bind(record.size_bytes)
        .bind(record.transferred_bytes)
        .bind(&record.status)
        .bind(&record.error)
        .bind(&record.task_id)
        .bind(&record.operator)
        .bind(&record.created_at)
        .bind(&record.finished_at)
        .execute(&self.pool)
        .await?;

        Ok(result.last_insert_rowid())
    }

    /// 更新已传输字节数。
    ///
    /// 数据库连接池只有 1 个连接，调用方必须节流（例如每 MiB 或每秒一次），
    /// 否则高频进度写入会与其它查询互相排队。
    pub async fn update_progress(
        &self,
        id: i64,
        transferred_bytes: i64,
    ) -> Result<(), TeamserverError> {
        sqlx::query("UPDATE ts_transfers SET transferred_bytes = ? WHERE id = ?")
            .bind(transferred_bytes)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 写入终态（或中间状态），可同时更新已传输字节数。
    pub async fn update_status(
        &self,
        id: i64,
        status: TransferStatus,
        error: Option<&str>,
        transferred_bytes: Option<i64>,
        finished_at: Option<&str>,
    ) -> Result<(), TeamserverError> {
        sqlx::query(
            "UPDATE ts_transfers SET status = ?, error = ?, transferred_bytes = COALESCE(?, transferred_bytes), finished_at = COALESCE(?, finished_at) WHERE id = ?",
        )
        .bind(status.as_str())
        .bind(error)
        .bind(transferred_bytes)
        .bind(finished_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 按 task id 更新终态；返回受影响行数（0 表示没有匹配记录）。
    pub async fn update_status_by_task(
        &self,
        task_id: &str,
        status: TransferStatus,
        error: Option<&str>,
        transferred_bytes: Option<i64>,
        finished_at: Option<&str>,
    ) -> Result<u64, TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_transfers SET status = ?, error = ?, transferred_bytes = COALESCE(?, transferred_bytes), finished_at = COALESCE(?, finished_at) WHERE task_id = ?",
        )
        .bind(status.as_str())
        .bind(error)
        .bind(transferred_bytes)
        .bind(finished_at)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 按 task id 更新进度。
    pub async fn update_progress_by_task(
        &self,
        task_id: &str,
        transferred_bytes: i64,
    ) -> Result<u64, TeamserverError> {
        let result = sqlx::query("UPDATE ts_transfers SET transferred_bytes = ? WHERE task_id = ?")
            .bind(transferred_bytes)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// 绑定 task id 并把状态推进到 `running`。
    pub async fn attach_task(
        &self,
        id: i64,
        task_id: &str,
        status: TransferStatus,
    ) -> Result<(), TeamserverError> {
        sqlx::query("UPDATE ts_transfers SET task_id = ?, status = ? WHERE id = ?")
            .bind(task_id)
            .bind(status.as_str())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 按主键查询单条记录。
    pub async fn get(&self, id: i64) -> Result<Option<TransferRecord>, TeamserverError> {
        let mut builder = QueryBuilder::<Sqlite>::new("SELECT ");
        builder.push(TRANSFER_COLUMNS);
        builder.push(" FROM ts_transfers WHERE id = ");
        builder.push_bind(id);
        builder.push(" LIMIT 1");
        let row = builder.build_query_as::<TransferRow>().fetch_optional(&self.pool).await?;
        Ok(row.map(TransferRecord::from))
    }

    /// 按 task id 查询单条记录。
    pub async fn get_by_task_id(
        &self,
        task_id: &str,
    ) -> Result<Option<TransferRecord>, TeamserverError> {
        let mut builder = QueryBuilder::<Sqlite>::new("SELECT ");
        builder.push(TRANSFER_COLUMNS);
        builder.push(" FROM ts_transfers WHERE task_id = ");
        builder.push_bind(task_id.to_owned());
        builder.push(" ORDER BY id DESC LIMIT 1");
        let row = builder.build_query_as::<TransferRow>().fetch_optional(&self.pool).await?;
        Ok(row.map(TransferRecord::from))
    }

    /// 分页查询，按创建时间倒序。
    pub async fn list(
        &self,
        filter: &TransferFilter,
    ) -> Result<Vec<TransferRecord>, TeamserverError> {
        let mut builder = QueryBuilder::<Sqlite>::new("SELECT ");
        builder.push(TRANSFER_COLUMNS);
        builder.push(" FROM ts_transfers WHERE 1 = 1");
        push_filters(&mut builder, filter);
        builder.push(" ORDER BY created_at DESC, id DESC");
        if let Some(limit) = filter.limit {
            builder.push(" LIMIT ").push_bind(limit);
            if let Some(offset) = filter.offset {
                builder.push(" OFFSET ").push_bind(offset);
            }
        }

        let rows = builder.build_query_as::<TransferRow>().fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(TransferRecord::from).collect())
    }

    /// 统计满足过滤条件的总条数。
    pub async fn count(&self, filter: &TransferFilter) -> Result<i64, TeamserverError> {
        let mut builder =
            QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM ts_transfers WHERE 1 = 1");
        push_filters(&mut builder, filter);
        let row: (i64,) = builder.build_query_as().fetch_one(&self.pool).await?;
        Ok(row.0)
    }

    /// 删除单条记录；返回是否删除成功。
    pub async fn delete(&self, id: i64) -> Result<bool, TeamserverError> {
        let result = sqlx::query("DELETE FROM ts_transfers WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 清空全部传输历史，返回删除条数。
    pub async fn clear(&self) -> Result<u64, TeamserverError> {
        let result = sqlx::query("DELETE FROM ts_transfers").execute(&self.pool).await?;
        Ok(result.rows_affected())
    }
}

/// 把过滤条件追加到查询构造器。
fn push_filters(builder: &mut QueryBuilder<'_, Sqlite>, filter: &TransferFilter) {
    if let Some(agent_id) = filter.agent_id {
        builder.push(" AND agent_id = ").push_bind(i64::from(agent_id));
    }
    if let Some(direction) = &filter.direction {
        builder.push(" AND direction = ").push_bind(direction.clone());
    }
    if let Some(status) = &filter.status {
        builder.push(" AND status = ").push_bind(status.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    /// 构造内存数据库，供仓储测试使用。
    async fn test_database() -> Database {
        Database::connect_in_memory().await.expect("in-memory database should open")
    }

    fn sample_record(agent_id: u32, direction: &str) -> TransferRecord {
        TransferRecord {
            id: None,
            agent_id,
            direction: direction.to_owned(),
            local_path: "C:\\local\\a.bin".to_owned(),
            remote_path: "C:\\remote\\a.bin".to_owned(),
            size_bytes: Some(1024),
            transferred_bytes: 0,
            status: TransferStatus::Pending.as_str().to_owned(),
            error: None,
            task_id: Some("2F".to_owned()),
            operator: Some("tester".to_owned()),
            created_at: "2026-10-22T00:00:00Z".to_owned(),
            finished_at: None,
        }
    }

    #[tokio::test]
    async fn create_and_list_round_trip() {
        let database = test_database().await;
        let repo = database.transfers();
        let id = repo.create(&sample_record(0xDEAD_BEEF, "upload")).await.expect("insert");

        let items = repo.list(&TransferFilter::default()).await.expect("list");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, Some(id));
        assert_eq!(items[0].agent_id, 0xDEAD_BEEF);
        assert_eq!(items[0].status, "pending");
    }

    #[tokio::test]
    async fn filters_by_agent_and_direction() {
        let database = test_database().await;
        let repo = database.transfers();
        repo.create(&sample_record(1, "upload")).await.expect("insert upload");
        repo.create(&sample_record(2, "download")).await.expect("insert download");

        let filter = TransferFilter {
            agent_id: Some(2),
            direction: Some("download".to_owned()),
            ..TransferFilter::default()
        };
        let items = repo.list(&filter).await.expect("list");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].agent_id, 2);
        assert_eq!(repo.count(&filter).await.expect("count"), 1);
    }

    #[tokio::test]
    async fn update_status_by_task_sets_terminal_state() {
        let database = test_database().await;
        let repo = database.transfers();
        repo.create(&sample_record(7, "download")).await.expect("insert");

        let affected = repo
            .update_status_by_task(
                "2F",
                TransferStatus::Success,
                None,
                Some(1024),
                Some("2026-10-22T00:01:00Z"),
            )
            .await
            .expect("update");
        assert_eq!(affected, 1);

        let items = repo.list(&TransferFilter::default()).await.expect("list");
        assert_eq!(items[0].status, "success");
        assert_eq!(items[0].transferred_bytes, 1024);
        assert_eq!(items[0].finished_at.as_deref(), Some("2026-10-22T00:01:00Z"));
    }

    #[tokio::test]
    async fn delete_and_clear() {
        let database = test_database().await;
        let repo = database.transfers();
        let first = repo.create(&sample_record(1, "upload")).await.expect("insert");
        repo.create(&sample_record(2, "upload")).await.expect("insert");

        assert!(repo.delete(first).await.expect("delete"));
        assert_eq!(repo.count(&TransferFilter::default()).await.expect("count"), 1);
        assert_eq!(repo.clear().await.expect("clear"), 1);
        assert_eq!(repo.count(&TransferFilter::default()).await.expect("count"), 0);
    }
}
