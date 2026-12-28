//! SQLite-backed persistence for the Red Cell teamserver.

// 测试允许 unwrap 断言；生产代码仍由 workspace lint 禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use tracing::instrument;

pub mod agents;
pub mod ai_budget_settings;
pub mod artifacts;
pub mod backup;
pub mod crypto;
pub mod ecdh;
pub mod error;
pub mod health;
pub mod jobs;
pub mod listeners;
pub mod loot;
pub mod loot_ops;
pub(crate) mod schema_repair;
pub mod settings;
pub mod transfers;
pub mod write_queue;

pub use agents::{AgentRepository, PersistedAgent};
pub use artifacts::ArtifactStore;
pub use backup::{DEFAULT_BACKUP_INTERVAL_SECS, DatabaseBackupScheduler};
pub use crypto::DbMasterKey;

/// 主密钥的来源，启动日志据此说明是否发生了迁移。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterKeyOrigin {
    /// 数据库里已有 `db.master_key`，直接使用。
    Database,
    /// 数据库里没有，取自旧版本 `<db>.key` 文件并已写回数据库。
    LegacyFile,
    /// 数据库与旧文件都没有，现场生成并写入数据库。
    Generated,
}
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
pub use listeners::{
    ListenerRepository, ListenerStatus, PersistedListener, PersistedListenerState,
};
pub use loot::{LootFilter, LootRecord, LootRepository};
pub use loot_ops::LootOrder;
pub use settings::SettingsRepository;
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

/// 空闲页占比阈值（0..1）。删除数据后 SQLite 只把页面标成空闲，文件不会自动缩小；
/// 空闲页超过该比例时启动期跑一次 `VACUUM` 把空间还给磁盘。
/// 取 0.25 是经验值：再低会让每次启动都重写整个库，收益不抵 IO 成本。
const VACUUM_FREELIST_RATIO: f64 = 0.25;

/// 触发 VACUUM 的最小页数。几页的小库即使一半是空闲页也没必要整库重写。
const VACUUM_MIN_PAGES: i64 = 2048;

/// Agent 命令回执默认保留的最大条数。
pub const DEFAULT_AGENT_RESPONSE_LIMIT: i64 = 50_000;

/// AI run 事件默认保留的最大条数。
pub const DEFAULT_AI_RUN_EVENT_LIMIT: i64 = 50_000;

/// Connection pool and repository factory for the teamserver database.
#[derive(Clone, Debug)]
pub struct Database {
    pool: SqlitePool,
    /// Master key used to encrypt/decrypt sensitive columns (agent session keys).
    master_key: Arc<DbMasterKey>,
    /// 数据库所在目录；下载产物等大文件统一落在该目录下，便于整体备份/迁移。
    data_dir: PathBuf,
    /// 本库专属的产物子目录名，取自数据库文件名（不含扩展名）。
    ///
    /// 多个 profile 库共用同一个数据目录时，各自写到 `artifacts/<库名>/`；
    /// 库与目录一一对应，清理时才能判断哪些文件确实没人引用。
    artifact_namespace: String,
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
        // 数据目录取数据库父目录：profiles/havoc.sqlite -> profiles/。
        // 必须转成绝对路径：命令行传进来的 profile 路径通常是相对的（profiles/xxx.yaotl），
        // 若原样落进路径字段，换个工作目录启动就找不到文件了。
        let data_dir = path
            .parent()
            .map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()))
            .unwrap_or_else(std::env::temp_dir);
        // 库名取文件主干：havoc.sqlite -> havoc。主干为空或非 UTF-8 时退回 `memory`，
        // 保证产物目录名永远可用，不会因为奇怪的 profile 文件名而写失败。
        let artifact_namespace = path
            .file_stem()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .map_or_else(|| "memory".to_owned(), str::to_owned);
        Self::connect_with_options_and_key_in(options, master_key, data_dir, artifact_namespace)
            .await
    }

    /// 读取或初始化数据库主密钥，然后返回正式连上的数据库。
    ///
    /// 启动顺序：先用临时随机密钥开池（顺带跑完迁移），从 `ts_settings`
    /// 读 `db.master_key`；库里没有时依次回退旧 `<db>.key` 文件内容、
    /// 现场生成新密钥，并把选定值写回数据库。之后关掉临时池，用真实
    /// 主密钥重新打开。
    ///
    /// `legacy_file_key` 由调用方从旧密钥文件读出（没有就传 `None`）；
    /// 旧文件的删除或改名由调用方在拿到 [`MasterKeyOrigin`] 后处理。
    #[instrument(fields(path = %path.as_ref().display()), skip(legacy_file_key))]
    pub async fn connect_with_persisted_master_key(
        path: impl AsRef<Path>,
        legacy_file_key: Option<DbMasterKey>,
    ) -> Result<(Self, MasterKeyOrigin), TeamserverError> {
        let path = path.as_ref();

        // 第一阶段：临时密钥只为跑迁移与读写设置表，不承载任何业务。
        let probe_key = DbMasterKey::random().map_err(TeamserverError::from)?;
        let probe = Self::connect_with_master_key(path, probe_key).await?;
        let settings = probe.settings();
        let stored = settings.load_db_master_key().await?;

        let (master_key, origin) = match stored {
            Some(key) => (key, MasterKeyOrigin::Database),
            None => match legacy_file_key {
                Some(key) => {
                    settings.save_db_master_key(&key).await?;
                    (key, MasterKeyOrigin::LegacyFile)
                }
                None => {
                    let key = DbMasterKey::random().map_err(TeamserverError::from)?;
                    settings.save_db_master_key(&key).await?;
                    (key, MasterKeyOrigin::Generated)
                }
            },
        };

        probe.close().await;

        // 第二阶段：正式打开；迁移已跑过，这里只做连接。
        let database = Self::connect_with_master_key(path, master_key).await?;
        Ok((database, origin))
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
        // 内存库没有磁盘身份，固定用 `memory` 作为产物命名空间（只影响诊断路径）。
        Self::connect_with_pool_limit(options, key, std::env::temp_dir(), "memory", 1).await
    }

    /// Build a database pool from fully-specified SQLite connection options and master key.
    #[instrument(skip(options, master_key))]
    pub async fn connect_with_options_and_key(
        options: SqliteConnectOptions,
        master_key: DbMasterKey,
    ) -> Result<Self, TeamserverError> {
        Self::connect_with_options_and_key_in(
            options,
            master_key,
            std::env::temp_dir(),
            "memory".to_owned(),
        )
        .await
    }

    /// 与 [`Self::connect_with_options_and_key`] 相同，但显式指定数据目录与产物命名空间。
    #[instrument(skip(options, master_key))]
    pub async fn connect_with_options_and_key_in(
        options: SqliteConnectOptions,
        master_key: DbMasterKey,
        data_dir: PathBuf,
        artifact_namespace: String,
    ) -> Result<Self, TeamserverError> {
        Self::connect_with_pool_limit(
            options,
            master_key,
            data_dir,
            &artifact_namespace,
            DB_MAX_CONNECTIONS,
        )
        .await
    }

    /// 按指定连接上限建立池；内存库传入 1，文件库传入 [`DB_MAX_CONNECTIONS`]。
    async fn connect_with_pool_limit(
        options: SqliteConnectOptions,
        master_key: DbMasterKey,
        data_dir: PathBuf,
        artifact_namespace: &str,
        max_connections: u32,
    ) -> Result<Self, TeamserverError> {
        // WAL mode enables concurrent readers, is required by `VACUUM INTO` hot
        // backups, and provides better crash-recovery guarantees than the default
        // delete-journal mode. busy_timeout 让并发写在锁上排队而不是立即报错。
        //
        // WAL 模式下官方推荐 `synchronous = NORMAL`（只在 checkpoint 时 fsync，避免每次提交卡盘），
        // 同时放大页缓存至 32 MiB、临时表驻内存、启用 256 MiB mmap，加速高频回执与 AI 检索。
        const DB_CACHE_SIZE_KIB: &str = "-32768";
        const DB_MMAP_SIZE_BYTES: &str = "268435456";
        const DB_WAL_AUTOCHECKPOINT_PAGES: &str = "1000";
        let options = options
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(DB_BUSY_TIMEOUT_SECS))
            .pragma("cache_size", DB_CACHE_SIZE_KIB)
            .pragma("temp_store", "MEMORY")
            .pragma("mmap_size", DB_MMAP_SIZE_BYTES)
            .pragma("wal_autocheckpoint", DB_WAL_AUTOCHECKPOINT_PAGES);
        let pool =
            SqlitePoolOptions::new().max_connections(max_connections).connect_with(options).await?;
        MIGRATOR.run(&pool).await?;
        // 迁移只看版本号：若某列曾被外部脚本提前加过、版本号却没记录，
        // 迁移会因 duplicate column 直接失败。补列改由这里的幂等检查兜底。
        schema_repair::run(&pool).await?;
        Ok(Self {
            pool,
            master_key: Arc::new(master_key),
            data_dir,
            artifact_namespace: artifact_namespace.to_owned(),
        })
    }

    /// 本库的载荷产物目录：`<数据目录>/artifacts/<库名>`。
    ///
    /// 构建产物与下载内容分开放：前者可随时按保留策略删除，后者属于作战数据。
    /// 按库分目录是为了让「记录」和「文件」能一一对账，避免多库共用目录时互相拖累。
    #[must_use]
    pub fn artifacts_dir(&self) -> PathBuf {
        self.data_dir.join("artifacts").join(&self.artifact_namespace)
    }

    /// 载荷产物的磁盘仓储（原子写 + SHA-256）。
    #[must_use]
    pub fn artifact_store(&self) -> ArtifactStore {
        ArtifactStore::new(&self.data_dir, &self.artifact_namespace)
    }

    /// 本库的产物命名空间（子目录名），供启动清扫与数据库自检使用。
    #[must_use]
    pub fn artifact_namespace(&self) -> &str {
        &self.artifact_namespace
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

    /// 借用当前数据库使用的主密钥（启动自检与旧密钥文件比对需要）。
    #[must_use]
    pub fn master_key(&self) -> &DbMasterKey {
        &self.master_key
    }

    /// Borrow the underlying SQLx connection pool.
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// 启动期滚动裁剪只增不删的历史表（命令回执 / AI run 事件）。
    ///
    /// 任何一步失败都只告警不阻断启动；裁剪上限按条数控制，避免长跑数月后
    /// 数据库无限膨胀拖慢查询与启动 VACUUM。
    pub async fn prune_history(&self) {
        match self
            .prune_history_with_limits(DEFAULT_AGENT_RESPONSE_LIMIT, DEFAULT_AI_RUN_EVENT_LIMIT)
            .await
        {
            Ok(removed) if removed > 0 => {
                tracing::info!(removed, "启动期历史表裁剪完成");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "启动期历史表裁剪失败，继续启动"),
        }
    }

    /// 按条数上限裁剪冷历史表，返回删除行数总和。
    ///
    /// 保留每张表最新 `limit` 行；`limit` 为 0 时清空该表。拆成可注入参数
    /// 便于单测用小上限覆盖。
    pub async fn prune_history_with_limits(
        &self,
        response_limit: i64,
        event_limit: i64,
    ) -> Result<u64, TeamserverError> {
        let responses = sqlx::query(
            "DELETE FROM ts_agent_responses WHERE id NOT IN \
             (SELECT id FROM ts_agent_responses ORDER BY id DESC LIMIT ?)",
        )
        .bind(response_limit.max(0))
        .execute(&self.pool)
        .await?
        .rows_affected();
        let events = sqlx::query(
            "DELETE FROM ts_ai_run_events WHERE rowid NOT IN \
             (SELECT rowid FROM ts_ai_run_events ORDER BY rowid DESC LIMIT ?)",
        )
        .bind(event_limit.max(0))
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(responses.saturating_add(events))
    }

    /// 库文件碎片过多时执行一次 `VACUUM`，把被删数据占用的空间还给磁盘。
    ///
    /// 只在启动期调用：`VACUUM` 会重写整个文件并持有写锁，运行期做会打断业务。
    /// 任何一步失败都只告警不阻断启动——体积优化不能变成可用性风险。
    pub async fn vacuum_if_fragmented(&self) {
        let freelist: i64 =
            match sqlx::query_scalar("PRAGMA freelist_count").fetch_one(&self.pool).await {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(%error, "读取 freelist_count 失败，跳过启动 VACUUM");
                    return;
                }
            };
        let page_count: i64 =
            match sqlx::query_scalar("PRAGMA page_count").fetch_one(&self.pool).await {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(%error, "读取 page_count 失败，跳过启动 VACUUM");
                    return;
                }
            };
        // page_count 理论上不会为 0（至少有一个 schema 页），这里仍然防一手除零。
        if page_count <= 0 || page_count < VACUUM_MIN_PAGES {
            return;
        }
        let ratio = freelist as f64 / page_count as f64;
        if ratio <= VACUUM_FREELIST_RATIO {
            return;
        }
        tracing::info!(freelist, page_count, ratio, "数据库空闲页占比过高，启动期执行 VACUUM");
        match sqlx::query("VACUUM").execute(&self.pool).await {
            Ok(_) => tracing::info!("启动期 VACUUM 完成"),
            Err(error) => tracing::warn!(%error, "启动期 VACUUM 失败，继续启动"),
        }
    }

    /// Access agent/session persistence methods.
    #[must_use]
    pub fn agents(&self) -> AgentRepository {
        AgentRepository::new(self.pool.clone())
    }

    /// Access listener persistence methods.
    #[must_use]
    pub fn listeners(&self) -> ListenerRepository {
        ListenerRepository::new(self.pool.clone())
    }

    /// Access captured-loot persistence methods.
    #[must_use]
    pub fn transfers(&self) -> TransferRepository {
        TransferRepository::new(self.pool.clone())
    }

    pub fn loot(&self) -> LootRepository {
        LootRepository::new(self.pool.clone(), self.loot_dir())
    }

    /// Access persisted agent-response history methods.
    #[must_use]
    pub fn agent_responses(&self) -> AgentResponseRepository {
        AgentResponseRepository::new(self.pool.clone())
    }

    /// Access payload build job persistence methods.
    #[must_use]
    pub fn payload_builds(&self) -> PayloadBuildRepository {
        PayloadBuildRepository::new(self.pool.clone())
    }

    /// Access ECDH listener keypair and session persistence methods.
    #[must_use]
    pub fn ecdh(&self) -> EcdhRepository {
        EcdhRepository::new(self.pool.clone(), Arc::clone(&self.master_key))
    }

    /// 打开通用键值设置仓储（界面配置的 AI 供应商与密钥）。
    ///
    /// 注意：密钥按用户要求明文落库，此仓储不需要主密钥。
    #[must_use]
    pub fn settings(&self) -> SettingsRepository {
        SettingsRepository::new(self.pool.clone())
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

    // ── 主密钥落库（ts_settings.db.master_key）──────────────────────────

    /// 首次启动带旧 `.key`：密钥并入数据库，来源标记为 `LegacyFile`。
    #[tokio::test]
    async fn persisted_master_key_migrates_from_legacy_file() {
        use super::{DbMasterKey, MasterKeyOrigin};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("demo.sqlite");
        let legacy = DbMasterKey::random().expect("rng");

        let (database, origin) = Database::connect_with_persisted_master_key(
            &path,
            Some(DbMasterKey::from_bytes(*legacy.as_bytes())),
        )
        .await
        .expect("first open");
        assert_eq!(origin, MasterKeyOrigin::LegacyFile);
        // 打开后用的必须是旧文件里的那把密钥，否则历史 agent 会话无法解密。
        assert_eq!(database.master_key().as_bytes(), legacy.as_bytes());

        // 库里必须真的存在明文主密钥行，这样删掉 .key 也不会丢密钥。
        let stored = database
            .settings()
            .get(super::settings::KEY_DB_MASTER_KEY)
            .await
            .expect("read setting")
            .expect("row exists");
        assert_eq!(stored.len(), 64, "主密钥按 64 位十六进制落库");
        assert_eq!(stored, legacy.to_hex());
        drop(database);

        // 第二次启动不再提供旧文件，仍应读回同一把密钥。
        let (again, origin) =
            Database::connect_with_persisted_master_key(&path, None).await.expect("second open");
        assert_eq!(origin, MasterKeyOrigin::Database);
        assert_eq!(again.master_key().as_bytes(), legacy.as_bytes());
    }

    /// 历史表裁剪：只保留每张表最新的 limit 行，旧行按 id 从旧到新清理。
    #[tokio::test]
    async fn prune_history_keeps_newest_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::connect(dir.path().join("prune.sqlite")).await.expect("connect");
        sqlx::query(
            "INSERT INTO ts_agents (agent_id, active, reason, hostname, username, domain_name, external_ip, internal_ip, process_name, base_address, process_pid, process_tid, process_ppid, process_arch, elevated, os_version, os_arch, sleep_delay, sleep_jitter, first_call_in, last_call_in) VALUES (1, 1, '', 'h', 'u', 'd', '1.1.1.1', '1.1.1.1', 'p', 0, 1, 1, 1, 'x64', 0, 'win', 'x64', 5, 0, 'now', 'now')",
        )
        .execute(db.pool())
        .await
        .expect("insert agent");
        for index in 0..5_i64 {
            sqlx::query(
                "INSERT INTO ts_agent_responses (agent_id, command_id, request_id, response_type, message, output, received_at) VALUES (1, 1, 1, 'test', 'm', ?, '2026-01-01T00:00:00Z')",
            )
            .bind(format!("out-{index}"))
            .execute(db.pool())
            .await
            .expect("insert response");
            sqlx::query(
                "INSERT INTO ts_ai_run_events (run_id, seq, body_json) VALUES (?, ?, '{}')",
            )
            .bind("run-test")
            .bind(index)
            .execute(db.pool())
            .await
            .expect("insert event");
        }
        let removed = db.prune_history_with_limits(2, 2).await.expect("prune");
        assert_eq!(removed, 6, "5-2 response + 5-2 event rows removed");
        let responses_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ts_agent_responses")
            .fetch_one(db.pool())
            .await
            .expect("count");
        let events_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ts_ai_run_events")
            .fetch_one(db.pool())
            .await
            .expect("count");
        assert_eq!(responses_left, 2);
        assert_eq!(events_left, 2);
        let newest_output: String =
            sqlx::query_scalar("SELECT output FROM ts_agent_responses ORDER BY id DESC LIMIT 1")
                .fetch_one(db.pool())
                .await
                .expect("newest response");
        assert_eq!(newest_output, "out-4");
    }

    /// 全新数据库：现场生成密钥并写入 `ts_settings`，来源标记为 `Generated`。
    #[tokio::test]
    async fn persisted_master_key_generates_and_reuses_for_fresh_database() {
        use super::MasterKeyOrigin;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fresh.sqlite");

        let (first, origin) =
            Database::connect_with_persisted_master_key(&path, None).await.expect("first open");
        assert_eq!(origin, MasterKeyOrigin::Generated);
        let first_key = *first.master_key().as_bytes();
        drop(first);

        let (second, origin) =
            Database::connect_with_persisted_master_key(&path, None).await.expect("second open");
        assert_eq!(origin, MasterKeyOrigin::Database);
        assert_eq!(second.master_key().as_bytes(), &first_key);
    }
    /// 旧库升级回归：先构造旧版 `ts_agents` AES/CTR 列与 `ts_links` 表，
    /// 再执行新迁移，确认列和 pivot 表都被清理掉。
    #[tokio::test]
    async fn legacy_crypto_columns_and_ts_links_upgrade_migration() {
        let db = Database::connect_in_memory().await.expect("db");
        for statement in [
            "ALTER TABLE ts_agents ADD COLUMN aes_key TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE ts_agents ADD COLUMN aes_iv TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE ts_agents ADD COLUMN aes_key_enc TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE ts_agents ADD COLUMN aes_iv_enc TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE ts_agents ADD COLUMN ctr_block_offset INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE ts_agents ADD COLUMN legacy_ctr INTEGER NOT NULL DEFAULT 1",
            "CREATE TABLE ts_links (parent_agent_id INTEGER NOT NULL, link_agent_id INTEGER NOT NULL, PRIMARY KEY (parent_agent_id, link_agent_id))",
        ] {
            sqlx::query(statement).execute(db.pool()).await.expect("seed legacy schema");
        }

        sqlx::raw_sql(include_str!("../migrations/20261227000000_drop_agent_aes_ctr.sql"))
            .execute(db.pool())
            .await
            .expect("drop legacy crypto columns");
        sqlx::raw_sql(include_str!("../migrations/20261228000000_drop_ts_links.sql"))
            .execute(db.pool())
            .await
            .expect("drop ts_links");

        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('ts_agents')")
                .fetch_all(db.pool())
                .await
                .expect("table info");
        for legacy in
            ["aes_key", "aes_iv", "aes_key_enc", "aes_iv_enc", "ctr_block_offset", "legacy_ctr"]
        {
            assert!(!columns.iter().any(|name| name == legacy), "{legacy} must be dropped");
        }
        let tables: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
                .fetch_all(db.pool())
                .await
                .expect("tables");
        assert!(!tables.iter().any(|name| name == "ts_links"), "ts_links must be dropped");
    }
}
