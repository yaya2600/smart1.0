//! Payload-build repository: job records for compiled agent artifacts.

use sqlx::{FromRow, SqlitePool};

use crate::database::TeamserverError;

/// Persisted payload build job record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadBuildRecord {
    /// Unique build identifier (UUID).
    pub id: String,
    /// Current build status: `"pending"`, `"running"`, `"done"`, `"error"`.
    pub status: String,
    /// Display name for the finished payload.
    pub name: String,
    /// Target CPU architecture.
    pub arch: String,
    /// Requested output format.
    pub format: String,
    /// Listener name embedded in the payload.
    pub listener: String,
    /// Agent type requested for this build (e.g. `"Demon"`, `"Phantom"`).
    pub agent_type: String,
    /// Optional sleep interval in seconds.
    pub sleep_secs: Option<i64>,
    /// Compiled payload bytes (populated when status is `"done"`).
    ///
    /// 新构建一律为 `None`：产物已改为落盘，路径写在 `artifact_path`。
    /// 该列只用于兼容旧库，等待一次性瘦身脚本搬走后置空。
    pub artifact: Option<Vec<u8>>,
    /// 产物在磁盘上的绝对路径；与 `artifact` 二选一。
    pub artifact_path: Option<String>,
    /// 产物字节的 SHA-256 十六进制摘要，用于校验落盘文件未被截断或篡改。
    pub artifact_sha256: Option<String>,
    /// Artifact size in bytes.
    pub size_bytes: Option<i64>,
    /// Error message (populated when status is `"error"`).
    pub error: Option<String>,
    /// For Archon DLL/ReflectiveDll builds: the randomized export function name
    /// injected at compile time.  `None` for all other agent types and formats.
    pub export_name: Option<String>,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 last-update timestamp.
    pub updated_at: String,
}

/// SQLite row shape for the `ts_payload_builds` table.
#[derive(Debug, FromRow)]
struct PayloadBuildRow {
    id: String,
    status: String,
    name: String,
    arch: String,
    format: String,
    listener: String,
    agent_type: String,
    sleep_secs: Option<i64>,
    artifact: Option<Vec<u8>>,
    artifact_path: Option<String>,
    artifact_sha256: Option<String>,
    size_bytes: Option<i64>,
    error: Option<String>,
    export_name: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<PayloadBuildRow> for PayloadBuildRecord {
    fn from(row: PayloadBuildRow) -> Self {
        Self {
            id: row.id,
            status: row.status,
            name: row.name,
            arch: row.arch,
            format: row.format,
            listener: row.listener,
            agent_type: row.agent_type,
            sleep_secs: row.sleep_secs,
            artifact: row.artifact,
            artifact_path: row.artifact_path,
            artifact_sha256: row.artifact_sha256,
            size_bytes: row.size_bytes,
            error: row.error,
            export_name: row.export_name,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// Lightweight payload build metadata without the artifact blob.
///
/// Used by list/status endpoints to avoid loading compiled payload bytes into memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadBuildSummary {
    /// Unique build identifier (UUID).
    pub id: String,
    /// Current build status: `"pending"`, `"running"`, `"done"`, `"error"`.
    pub status: String,
    /// Display name for the finished payload.
    pub name: String,
    /// Target CPU architecture.
    pub arch: String,
    /// Requested output format.
    pub format: String,
    /// Listener name embedded in the payload.
    pub listener: String,
    /// Agent type requested for this build (e.g. `"Demon"`, `"Phantom"`).
    pub agent_type: String,
    /// Optional sleep interval in seconds.
    pub sleep_secs: Option<i64>,
    /// Artifact size in bytes.
    pub size_bytes: Option<i64>,
    /// Error message (populated when status is `"error"`).
    pub error: Option<String>,
    /// For Archon DLL/ReflectiveDll builds: the randomized export function name.
    pub export_name: Option<String>,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 last-update timestamp.
    pub updated_at: String,
}

/// SQLite row shape for summary projections (no artifact column).
#[derive(Debug, FromRow)]
struct PayloadBuildSummaryRow {
    id: String,
    status: String,
    name: String,
    arch: String,
    format: String,
    listener: String,
    agent_type: String,
    sleep_secs: Option<i64>,
    size_bytes: Option<i64>,
    error: Option<String>,
    export_name: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<PayloadBuildSummaryRow> for PayloadBuildSummary {
    fn from(row: PayloadBuildSummaryRow) -> Self {
        Self {
            id: row.id,
            status: row.status,
            name: row.name,
            arch: row.arch,
            format: row.format,
            listener: row.listener,
            agent_type: row.agent_type,
            sleep_secs: row.sleep_secs,
            size_bytes: row.size_bytes,
            error: row.error,
            export_name: row.export_name,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// Repository for payload build job persistence.
#[derive(Clone, Debug)]
pub struct PayloadBuildRepository {
    pool: SqlitePool,
}

/// 产物保留策略的执行清单。
#[derive(Clone, Debug, Default)]
pub struct ArtifactPrunePlan {
    /// 超出保留数量的 `done` 记录：`(构建 id, 产物路径)`，行与文件都要删。
    pub expired: Vec<(String, Option<String>)>,
    /// 已失效的 `stale` 记录：`(构建 id, 产物路径)`，只删文件、保留行。
    pub stale: Vec<(String, String)>,
}

impl PayloadBuildRepository {
    /// Create a new payload build repository from a shared pool.
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Insert a new payload build job record.
    pub async fn create(&self, record: &PayloadBuildRecord) -> Result<(), TeamserverError> {
        sqlx::query(
            r#"
            INSERT INTO ts_payload_builds (
                id, status, name, arch, format, listener, agent_type, sleep_secs,
                artifact, artifact_path, artifact_sha256, size_bytes, error,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&record.id)
        .bind(&record.status)
        .bind(&record.name)
        .bind(&record.arch)
        .bind(&record.format)
        .bind(&record.listener)
        .bind(&record.agent_type)
        .bind(record.sleep_secs)
        .bind(&record.artifact)
        .bind(&record.artifact_path)
        .bind(&record.artifact_sha256)
        .bind(record.size_bytes)
        .bind(&record.error)
        .bind(&record.created_at)
        .bind(&record.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetch a single build record by id.
    pub async fn get(&self, id: &str) -> Result<Option<PayloadBuildRecord>, TeamserverError> {
        let row =
            sqlx::query_as::<_, PayloadBuildRow>("SELECT * FROM ts_payload_builds WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(Into::into))
    }

    /// List all build records, ordered by creation time descending.
    pub async fn list(&self) -> Result<Vec<PayloadBuildRecord>, TeamserverError> {
        let rows = sqlx::query_as::<_, PayloadBuildRow>(
            "SELECT * FROM ts_payload_builds ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Fetch metadata for a single build record by id, excluding the artifact blob.
    pub async fn get_summary(
        &self,
        id: &str,
    ) -> Result<Option<PayloadBuildSummary>, TeamserverError> {
        const QUERY: &str = "\
            SELECT id, status, name, arch, format, listener, agent_type, sleep_secs, \
                   size_bytes, error, export_name, created_at, updated_at \
            FROM ts_payload_builds WHERE id = ?";
        let row = sqlx::query_as::<_, PayloadBuildSummaryRow>(QUERY)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Into::into))
    }

    /// 列出界面可见的构建记录，按创建时间倒序。
    ///
    /// 只返回 `status = 'done'` 的记录：失败（`error`）与失效（`stale`）的行
    /// 没有可下载的产物，列出来只会让用户看到「有记录、点开没文件」。
    /// 失败原因仍保留在库里，需要排查时直接查表，不必占用列表位。
    pub async fn list_summaries(&self) -> Result<Vec<PayloadBuildSummary>, TeamserverError> {
        const QUERY: &str = "\
            SELECT id, status, name, arch, format, listener, agent_type, sleep_secs, \
                   size_bytes, error, export_name, created_at, updated_at \
            FROM ts_payload_builds WHERE status = 'done' ORDER BY created_at DESC";
        let rows = sqlx::query_as::<_, PayloadBuildSummaryRow>(QUERY).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Mark all `"done"` payload build records for `listener` as `"stale"`.
    ///
    /// Called when a listener's configuration is updated so that existing
    /// artifacts embedding the old callback address can no longer be downloaded.
    /// Returns the number of records invalidated.
    pub async fn invalidate_done_builds_for_listener(
        &self,
        listener: &str,
        updated_at: &str,
    ) -> Result<u64, TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_payload_builds SET status = 'stale', updated_at = ? \
             WHERE listener = ? AND status = 'done'",
        )
        .bind(updated_at)
        .bind(listener)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Update the status and optional artifact of a build record.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_status(
        &self,
        id: &str,
        status: &str,
        name: Option<&str>,
        artifact: Option<&[u8]>,
        size_bytes: Option<i64>,
        error: Option<&str>,
        export_name: Option<&str>,
        updated_at: &str,
    ) -> Result<bool, TeamserverError> {
        let result = sqlx::query(
            r#"
            UPDATE ts_payload_builds
            SET status = ?,
                name = COALESCE(?, name),
                artifact = COALESCE(?, artifact),
                size_bytes = COALESCE(?, size_bytes),
                error = COALESCE(?, error),
                export_name = COALESCE(?, export_name),
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(status)
        .bind(name)
        .bind(artifact)
        .bind(size_bytes)
        .bind(error)
        .bind(export_name)
        .bind(updated_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
    /// 只取产物的磁盘路径，避免为了删文件把旧库里几十 MB 的 BLOB 读进内存。
    ///
    /// 外层 `None` 表示记录不存在；内层 `None` 表示记录存在但产物尚未落盘
    /// （待构建、构建失败，或旧库里只有内联 BLOB）。
    pub async fn artifact_path_for(
        &self,
        id: &str,
    ) -> Result<Option<Option<String>>, TeamserverError> {
        let path: Option<Option<String>> =
            sqlx::query_scalar("SELECT artifact_path FROM ts_payload_builds WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(path)
    }

    /// 构建完成后写入产物元数据：只存路径与 SHA-256，`artifact` 列显式置空。
    ///
    /// 不复用 `update_status`：那条语句会把 BLOB 写回库，正是体积失控的来源。
    #[allow(clippy::too_many_arguments)]
    pub async fn mark_done_with_artifact(
        &self,
        id: &str,
        name: &str,
        artifact_path: &str,
        artifact_sha256: &str,
        size_bytes: i64,
        export_name: Option<&str>,
        updated_at: &str,
    ) -> Result<bool, TeamserverError> {
        let result = sqlx::query(
            r#"
            UPDATE ts_payload_builds
            SET status = 'done',
                name = ?,
                artifact = NULL,
                artifact_path = ?,
                artifact_sha256 = ?,
                size_bytes = ?,
                error = NULL,
                export_name = COALESCE(?, export_name),
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(name)
        .bind(artifact_path)
        .bind(artifact_sha256)
        .bind(size_bytes)
        .bind(export_name)
        .bind(updated_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 把旧库里内联的 `artifact` BLOB 置空，保留其余元数据。
    ///
    /// 供一次性瘦身脚本使用；幂等，重复调用无副作用。
    pub async fn clear_artifact_blob(
        &self,
        id: &str,
        updated_at: &str,
    ) -> Result<bool, TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_payload_builds SET artifact = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(updated_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 清掉失效产物的落盘位置：文件已由调用方删除，这里把路径与内联 BLOB 一并置空。
    ///
    /// 记录行保留（`stale` 语义要留给界面解释），但不该再指向任何文件；
    /// 置空后 `plan_artifact_prune` 也不会再次选中它。
    pub async fn clear_artifact_storage(
        &self,
        id: &str,
        updated_at: &str,
    ) -> Result<bool, TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_payload_builds \
             SET artifact = NULL, artifact_path = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(updated_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 记录「产物文件已丢失」：把记录标成失败并清空路径，界面不再展示坏载荷。
    ///
    /// 只在用户点下载、且磁盘文件与内联 BLOB 都拿不到产物时调用。
    /// 启动阶段不主动改状态：外置盘暂时未挂载时，整批记录会被误判成损坏。
    pub async fn mark_artifact_lost(
        &self,
        id: &str,
        error: &str,
        updated_at: &str,
    ) -> Result<bool, TeamserverError> {
        let result = sqlx::query(
            "UPDATE ts_payload_builds \
             SET status = 'error', error = ?, artifact = NULL, artifact_path = NULL, \
                 updated_at = ? \
             WHERE id = ?",
        )
        .bind(error)
        .bind(updated_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 查找本库中相同 SHA-256、且仍然落在磁盘上的产物路径，用于构建产物去重。
    ///
    /// 只在本库内复用：产物按库分目录存放（`artifacts/<库名>/`），
    /// 跨库共享同一个文件后，「删掉一条记录」就无法判断文件是否还有别人在用。
    pub async fn artifact_path_by_sha(
        &self,
        artifact_sha256: &str,
    ) -> Result<Option<String>, TeamserverError> {
        let path = sqlx::query_scalar::<_, String>(
            "SELECT artifact_path FROM ts_payload_builds \
             WHERE artifact_sha256 = ? AND artifact_path IS NOT NULL AND status = 'done' \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(artifact_sha256)
        .fetch_optional(&self.pool)
        .await?;
        Ok(path)
    }

    /// 取本库所有记录里的产物路径（不过滤状态），供启动清扫做「记录 ↔ 文件」对账。
    ///
    /// 返回去重后的绝对路径字符串；空路径（`stale` 记录清空后）自动跳过。
    pub async fn all_artifact_paths(&self) -> Result<Vec<String>, TeamserverError> {
        let paths = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT artifact_path FROM ts_payload_builds \
             WHERE artifact_path IS NOT NULL AND artifact_path <> ''",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(paths)
    }

    /// 统计本库中还有多少条记录指向同一个产物文件。
    ///
    /// 删除记录或裁剪产物前用它判断文件是否被别的构建行共用：
    /// 共用时只删行，文件留给还在引用它的记录。
    pub async fn count_artifact_path_refs(
        &self,
        artifact_path: &str,
    ) -> Result<i64, TeamserverError> {
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM ts_payload_builds WHERE artifact_path = ?",
        )
        .bind(artifact_path)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    /// 计算产物保留策略：哪些 `done` 记录整行删除、哪些 `stale` 记录只删文件。
    ///
    /// 保留条件同时受「份数」和「总字节」两条上限约束，任一条超了就从未尾开始删：
    /// 份数管不住体积（一次构建 20 MB 上下，20 份就是 400 MB），字节管不住份数
    /// （小产物可以留很多份）。体积按不同路径累计，同一文件被多条记录引用时只算一次。
    pub async fn plan_artifact_prune(
        &self,
        keep: i64,
        max_bytes: i64,
    ) -> Result<ArtifactPrunePlan, TeamserverError> {
        let rows = sqlx::query_as::<_, (String, Option<String>, i64)>(
            "SELECT id, artifact_path, COALESCE(size_bytes, 0) FROM ts_payload_builds \
             WHERE status = 'done' ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut expired = Vec::new();
        let mut kept_paths = std::collections::HashSet::new();
        let mut kept_rows = 0_i64;
        let mut kept_bytes = 0_i64;
        for (id, path, size_bytes) in rows {
            // 同一路径只计一次体积，避免去重后多条记录重复吃掉预算。
            let unique_cost = match path.as_deref() {
                Some(path) if kept_paths.insert(path.to_owned()) => size_bytes.max(0),
                _ => 0,
            };
            // 份数和字节都还有余量才保留；先用 `saturating_add` 防止超大值溢出。
            if kept_rows < keep && kept_bytes.saturating_add(unique_cost) <= max_bytes {
                kept_rows += 1;
                kept_bytes += unique_cost;
            } else {
                expired.push((id, path));
            }
        }

        let stale = sqlx::query_as::<_, (String, String)>(
            "SELECT id, artifact_path FROM ts_payload_builds \
             WHERE status = 'stale' AND artifact_path IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(ArtifactPrunePlan { expired, stale })
    }

    /// 删除一条载荷构建记录（含同行保存的 artifact 产物）。
    ///
    /// 幂等：记录已不存在时返回 `false`，由 API 层转换成 404。
    pub async fn delete(&self, id: &str) -> Result<bool, TeamserverError> {
        let result = sqlx::query("DELETE FROM ts_payload_builds WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
