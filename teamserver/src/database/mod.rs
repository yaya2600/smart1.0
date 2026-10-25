//! SQLite-backed persistence for the Red Cell teamserver.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tracing::instrument;

pub mod agent_groups;
pub mod agents;
pub mod audit;
pub mod audit_pruner;
pub mod backup;
pub mod crypto;
pub mod ecdh;
pub mod error;
pub mod health;
pub mod jobs;
pub mod links;
pub mod listener_access;
pub mod listeners;
pub mod loot;
pub mod operators;
pub mod transfers;
pub mod write_queue;

pub use agent_groups::AgentGroupRepository;
pub use agents::{AgentRepository, PersistedAgent};
pub use audit::{AuditLogEntry, AuditLogFilter, AuditLogRepository};
pub use audit_pruner::{
    AuditLogPruner, DEFAULT_AUDIT_PRUNE_INTERVAL_SECS, DEFAULT_AUDIT_RETENTION_DAYS,
};
pub use backup::{DEFAULT_BACKUP_INTERVAL_SECS, DatabaseBackupScheduler};
pub use crypto::DbMasterKey;
pub use ecdh::EcdhRepository;
pub use error::TeamserverError;
pub use health::{
    DEFAULT_DEGRADED_THRESHOLD, DEFAULT_PROBE_SECS, DEFAULT_QUERY_TIMEOUT_SECS,
    DatabaseHealthMonitor, DatabaseHealthState,
};
pub use jobs::{
    AgentResponseRecord, AgentResponseRepository, PayloadBuildRecord, PayloadBuildRepository,
    PayloadBuildSummary,
};
pub use links::{LinkRecord, LinkRepository};
pub use listener_access::ListenerAccessRepository;
pub use listeners::{
    ListenerRepository, ListenerStatus, PersistedListener, PersistedListenerState,
};
pub use loot::{LootFilter, LootRecord, LootRepository};
pub use operators::{OperatorRepository, PersistedOperator};
pub use transfers::{
    TransferDirection, TransferFilter, TransferRecord, TransferRepository, TransferStatus,
};
pub use write_queue::{DEFAULT_WRITE_QUEUE_CAPACITY, DeferredWrite, WriteQueue};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// SQLite 连接池上限（连接数）。
///
/// 为什么不是 1：WAL 模式支持「多读 + 单写」，单连接会把所有并发只读查询
/// 压进同一条队列。实测 master 多个轮询 hook 并发请求时，日志里出现 3.4 秒
/// 「等待连接」记录，健康检查因此被拖到 8 秒超时、界面误判为断线。
/// 放宽到 8 后读请求真正并行；写请求由 busy_timeout 排队，不会直接失败。
const DB_MAX_CONNECTIONS: u32 = 8;

/// SQLite 写锁等待上限，单位秒。
///
/// WAL 下写者互斥：第二个写者在 busy_timeout 内自动重试，而不是立刻返回
/// `SQLITE_BUSY`。取 5 秒，覆盖一次普通事务的持锁时长，又不至于让请求卡死。
const DB_BUSY_TIMEOUT_SECS: u64 = 5;

/// Connection pool and repository factory for the teamserver database.
#[derive(Clone, Debug)]
pub struct Database {
    pool: SqlitePool,
    /// Master key used to encrypt/decrypt sensitive columns (agent session keys).
    master_key: Arc<DbMasterKey>,
    /// 数据库所在目录；下载产物等大文件统一落在该目录下，便于整体备份/迁移。
    data_dir: PathBuf,
}

impl Database {
    /// Open a SQLite database at `path` with a provided master key.
    ///
    /// The master key is used to encrypt and decrypt the `aes_key` / `aes_iv`
    /// columns in the `ts_agents` table.  It must be loaded from the key file
    /// before calling this function; see `load_or_create_master_key` in `main.rs`.
    #[instrument(fields(path = %path.as_ref().display()), skip(master_key))]
    pub async fn connect_with_master_key(
        path: impl AsRef<Path>,
        master_key: DbMasterKey,
    ) -> Result<Self, TeamserverError> {
        let path = path.as_ref();
        let options =
            SqliteConnectOptions::new().filename(path).create_if_missing(true).foreign_keys(true);
        // 产物目录取数据库父目录：profiles/havoc.sqlite -> profiles/loot/。
        let data_dir = path.parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
        Self::connect_with_options_and_key_in(options, master_key, data_dir).await
    }

    /// Open a SQLite database at `path` with a **random** ephemeral master key.
    ///
    /// Intended for tests and dev tooling.  Do **not** use this in production —
    /// data written with one ephemeral key cannot be read back after a restart.
    #[instrument(fields(path = %path.as_ref().display()))]
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, TeamserverError> {
        let key = DbMasterKey::random()?;
        Self::connect_with_master_key(path, key).await
    }

    /// Open an in-memory SQLite database with a random ephemeral master key.
    ///
    /// All data is lost when the pool is closed.  Used in tests.
    #[instrument]
    pub async fn connect_in_memory() -> Result<Self, TeamserverError> {
        let key = DbMasterKey::random()?;
        let options = SqliteConnectOptions::new().filename(":memory:").foreign_keys(true);
        // `:memory:` 的每个连接都是一个独立数据库，多连接会看到不同的库，
        // 因此内存库强制单连接；文件库才使用共享池上限。
        Self::connect_with_pool_limit(options, key, std::env::temp_dir(), 1).await
    }

    /// Build a database pool from fully-specified SQLite connection options and master key.
    #[instrument(skip(options, master_key))]
    pub async fn connect_with_options_and_key(
        options: SqliteConnectOptions,
        master_key: DbMasterKey,
    ) -> Result<Self, TeamserverError> {
        Self::connect_with_options_and_key_in(options, master_key, std::env::temp_dir()).await
    }

    /// 与 [`Self::connect_with_options_and_key`] 相同，但显式指定产物目录。
    #[instrument(skip(options, master_key))]
    pub async fn connect_with_options_and_key_in(
        options: SqliteConnectOptions,
        master_key: DbMasterKey,
        data_dir: PathBuf,
    ) -> Result<Self, TeamserverError> {
        Self::connect_with_pool_limit(options, master_key, data_dir, DB_MAX_CONNECTIONS).await
    }

    /// 按指定连接上限建立池；内存库传入 1，文件库传入 [`DB_MAX_CONNECTIONS`]。
    async fn connect_with_pool_limit(
        options: SqliteConnectOptions,
        master_key: DbMasterKey,
        data_dir: PathBuf,
        max_connections: u32,
    ) -> Result<Self, TeamserverError> {
        // WAL mode enables concurrent readers, is required by `VACUUM INTO` hot
        // backups, and provides better crash-recovery guarantees than the default
        // delete-journal mode. busy_timeout 让并发写在锁上排队而不是立即报错。
        let options = options
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(DB_BUSY_TIMEOUT_SECS));
        let pool =
            SqlitePoolOptions::new().max_connections(max_connections).connect_with(options).await?;
        MIGRATOR.run(&pool).await?;
        Ok(Self { pool, master_key: Arc::new(master_key), data_dir })
    }

    /// 下载产物目录：`<数据库目录>/loot`。
    ///
    /// 该目录与数据库同卷，`persist_download` 可以先用 `rename` 接管暂存文件；
    /// 跨卷时再退化为复制 + 删除。
    #[must_use]
    pub fn loot_dir(&self) -> PathBuf {
        self.data_dir.join("loot")
    }

    /// Build a database pool from fully-specified SQLite connection options.
    ///
    /// Generates a random ephemeral master key.  Use [`Self::connect_with_options_and_key`]
    /// when a stable key is required.
    #[instrument(skip(options))]
    pub async fn connect_with_options(
        options: SqliteConnectOptions,
    ) -> Result<Self, TeamserverError> {
        let key = DbMasterKey::random()?;
        Self::connect_with_options_and_key(options, key).await
    }

    /// Borrow the underlying SQLx connection pool.
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Access agent/session persistence methods.
    #[must_use]
    pub fn agents(&self) -> AgentRepository {
        AgentRepository::new(self.pool.clone(), self.master_key.clone())
    }

    /// Access listener persistence methods.
    #[must_use]
    pub fn listeners(&self) -> ListenerRepository {
        ListenerRepository::new(self.pool.clone())
    }

    /// Access pivot-link persistence methods.
    #[must_use]
    pub fn links(&self) -> LinkRepository {
        LinkRepository::new(self.pool.clone())
    }

    /// Access captured-loot persistence methods.
    #[must_use]
    pub fn transfers(&self) -> TransferRepository {
        TransferRepository::new(self.pool.clone())
    }

    pub fn loot(&self) -> LootRepository {
        LootRepository::new(self.pool.clone())
    }

    /// Access persisted agent-response history methods.
    #[must_use]
    pub fn agent_responses(&self) -> AgentResponseRepository {
        AgentResponseRepository::new(self.pool.clone())
    }

    /// Access structured audit-log persistence methods.
    #[must_use]
    pub fn audit_log(&self) -> AuditLogRepository {
        AuditLogRepository::new(self.pool.clone())
    }

    /// Access runtime-operator persistence methods.
    #[must_use]
    pub fn operators(&self) -> OperatorRepository {
        OperatorRepository::new(self.pool.clone())
    }

    /// Access payload build job persistence methods.
    #[must_use]
    pub fn payload_builds(&self) -> PayloadBuildRepository {
        PayloadBuildRepository::new(self.pool.clone())
    }

    /// Access agent group and operator group-access persistence methods.
    #[must_use]
    pub fn agent_groups(&self) -> AgentGroupRepository {
        AgentGroupRepository::new(self.pool.clone())
    }

    /// Access per-listener operator allow-list persistence methods.
    #[must_use]
    pub fn listener_access(&self) -> ListenerAccessRepository {
        ListenerAccessRepository::new(self.pool.clone())
    }

    /// Access ECDH listener keypair and session persistence methods.
    #[must_use]
    pub fn ecdh(&self) -> EcdhRepository {
        EcdhRepository::new(self.pool.clone(), Arc::clone(&self.master_key))
    }

    /// Close the SQLite pool and wait for all checked-out connections to return.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Run a cheap `SELECT 1` query to verify database connectivity.
    ///
    /// Returns `true` if the query completes within `timeout`, `false` if it times
    /// out or returns an error.
    pub async fn probe(&self, timeout: std::time::Duration) -> bool {
        tokio::time::timeout(timeout, sqlx::query("SELECT 1").execute(&self.pool))
            .await
            .is_ok_and(|result| result.is_ok())
    }
}

fn bool_to_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

fn bool_from_i64(field: &'static str, value: i64) -> Result<bool, TeamserverError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid_value(field, "expected 0 or 1")),
    }
}

fn u32_from_i64(field: &'static str, value: i64) -> Result<u32, TeamserverError> {
    u32::try_from(value).map_err(|_| invalid_value(field, "value does not fit in u32"))
}

fn u64_from_i64(field: &'static str, value: i64) -> Result<u64, TeamserverError> {
    u64::try_from(value).map_err(|_| invalid_value(field, "value does not fit in u64"))
}

fn i64_from_u64(field: &'static str, value: u64) -> Result<i64, TeamserverError> {
    i64::try_from(value).map_err(|_| invalid_value(field, "value does not fit in i64"))
}

fn invalid_value(field: &'static str, message: &str) -> TeamserverError {
    TeamserverError::InvalidPersistedValue { field, message: message.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::{Database, bool_from_i64, i64_from_u64, u32_from_i64, u64_from_i64};

    // ── bool_from_i64 tests ─────────────────────────────────────────────

    #[test]
    fn bool_from_i64_accepts_sqlite_boolean_values() {
        assert_eq!(bool_from_i64("active", 0).ok(), Some(false));
        assert_eq!(bool_from_i64("active", 1).ok(), Some(true));
    }

    #[test]
    fn bool_from_i64_rejects_out_of_range_values() {
        assert!(bool_from_i64("active", 2).is_err());
        assert!(bool_from_i64("active", -1).is_err());
        assert!(bool_from_i64("active", i64::MIN).is_err());
        assert!(bool_from_i64("active", i64::MAX).is_err());
    }

    // ── i64_from_u64 tests ──────────────────────────────────────────────

    #[test]
    fn i64_from_u64_accepts_zero() {
        assert_eq!(i64_from_u64("field", 0).expect("zero"), 0);
    }

    #[test]
    fn i64_from_u64_accepts_one() {
        assert_eq!(i64_from_u64("field", 1).expect("one"), 1);
    }

    #[test]
    fn i64_from_u64_accepts_i64_max() {
        let val = i64::MAX as u64;
        assert_eq!(i64_from_u64("field", val).expect("i64::MAX"), i64::MAX);
    }

    #[test]
    fn i64_from_u64_rejects_i64_max_plus_one() {
        let val = i64::MAX as u64 + 1;
        assert!(i64_from_u64("field", val).is_err());
    }

    #[test]
    fn i64_from_u64_rejects_values_bigger_than_sqlite_integer() {
        assert!(i64_from_u64("base_address", u64::MAX).is_err());
    }

    // ── u32_from_i64 tests ──────────────────────────────────────────────

    #[test]
    fn u32_from_i64_accepts_zero() {
        assert_eq!(u32_from_i64("field", 0).expect("zero"), 0u32);
    }

    #[test]
    fn u32_from_i64_accepts_u32_max() {
        assert_eq!(u32_from_i64("field", i64::from(u32::MAX)).expect("u32::MAX"), u32::MAX);
    }

    #[test]
    fn u32_from_i64_rejects_negative() {
        assert!(u32_from_i64("field", -1).is_err());
        assert!(u32_from_i64("field", i64::MIN).is_err());
    }

    #[test]
    fn u32_from_i64_rejects_above_u32_max() {
        assert!(u32_from_i64("field", i64::from(u32::MAX) + 1).is_err());
        assert!(u32_from_i64("field", i64::MAX).is_err());
    }

    // ── u64_from_i64 tests ──────────────────────────────────────────────

    #[test]
    fn u64_from_i64_accepts_zero() {
        assert_eq!(u64_from_i64("field", 0).expect("zero"), 0u64);
    }

    #[test]
    fn u64_from_i64_accepts_i64_max() {
        assert_eq!(u64_from_i64("field", i64::MAX).expect("i64::MAX"), i64::MAX as u64);
    }

    #[test]
    fn u64_from_i64_rejects_negative() {
        assert!(u64_from_i64("field", -1).is_err());
        assert!(u64_from_i64("field", i64::MIN).is_err());
    }

    // ── Database connection error tests ─────────────────────────────────

    #[tokio::test]
    async fn connect_returns_error_for_nonexistent_parent_directory() {
        let result = Database::connect("/nonexistent/parent/dir/test.sqlite").await;
        assert!(result.is_err(), "expected error for path with nonexistent parent directory");
    }

    #[tokio::test]
    async fn connect_returns_error_for_unwritable_path() {
        // /proc is a read-only filesystem on Linux; SQLite cannot create files there.
        let result = Database::connect("/proc/fake_dir/test.sqlite").await;
        assert!(result.is_err(), "expected error for unwritable path");
    }
}
