//! 知识库文件的定位、打开与权限收紧。
//!
//! 知识库是**可丢弃**数据：删掉 `knowledge.db` 只会丢索引，不会丢会话或凭据。
//! 因此这里不做团队库那套 `sqlx::migrate!` 目录迁移，而是直接打开文件并跑
//! [`super::schema::apply_migrations`]，版本号由 SQLite 的 `PRAGMA user_version`
//! 记录。
//!
//! 文件布局依据 `docs/AI-KNOWLEDGE-PLAN.md` §4.3：
//! `%LOCALAPPDATA%\smartlink\ai\knowledge.db`。非 Windows 走 XDG 数据目录。
//! 测试与多实例场景可用环境变量 `SMARTLINK_KNOWLEDGE_DB` 覆盖完整路径。

use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

use super::schema::{AppliedSchema, KnowledgeError, apply_migrations};

/// 厂商子目录名；与团队库、日志目录同级，便于整体备份或删除。
pub const KNOWLEDGE_VENDOR_DIR: &str = "smartlink";
/// AI 数据子目录名；`knowledge.db`、后续的 `models/` 都放在这里。
pub const KNOWLEDGE_AI_DIR: &str = "ai";
/// 知识库文件名。
pub const KNOWLEDGE_DB_FILE: &str = "knowledge.db";
/// 覆写完整数据库路径的环境变量；测试与多实例隔离用。
pub const KNOWLEDGE_DB_ENV: &str = "SMARTLINK_KNOWLEDGE_DB";
/// SQLite 忙等上限：索引写入与检索并发时，等锁而不是立刻报错。
pub const KNOWLEDGE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// 连接池上限。索引是单写入者，检索是短查询，2 条连接足够且省内存。
pub const KNOWLEDGE_POOL_MAX_CONNECTIONS: u32 = 2;

/// 已打开的知识库。
///
/// 持有连接池和文件路径；`Drop` 时由 sqlx 关闭连接，不做额外清理，
/// 避免误删用户的索引文件。
#[derive(Debug, Clone)]
pub struct KnowledgeStore {
    /// SQLite 连接池；所有读写都从这里取连接。
    pool: SqlitePool,
    /// 数据库文件的绝对路径；用于日志与排错。
    path: PathBuf,
}

impl KnowledgeStore {
    /// 打开（必要时创建）指定路径的知识库，并把 schema 升到当前版本。
    ///
    /// 打开顺序固定：建父目录 → 收紧目录权限 → 连接 → 建库文件 → 跑迁移。
    /// 迁移失败时文件保留，但调用方会拿到错误，不会带着半套表继续跑。
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            harden_directory(parent)?;
        }
        let pool = connect_pool(&path).await?;
        // 文件此刻已由 SQLite 创建；收紧权限要在写入任何索引之前。
        harden_file(&path)?;
        apply_migrations(&pool).await?;
        tracing::info!(path = %path.display(), "知识库已打开");
        Ok(Self { pool, path })
    }

    /// 按默认规则打开：环境变量优先，其次平台数据目录。
    pub async fn open_default() -> Result<Self, KnowledgeError> {
        Self::open(default_database_path()).await
    }

    /// 连接池句柄；sqlx 的池本身是 `Clone`，调用方无需再包一层。
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// 数据库文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 显式再跑一次迁移；`open` 已调用，测试与诊断用。
    pub async fn migrate(&self) -> Result<AppliedSchema, KnowledgeError> {
        apply_migrations(&self.pool).await
    }
}

/// 建连接池。单文件 + WAL，允许索引任务与检索查询并发读。
async fn connect_pool(path: &Path) -> Result<SqlitePool, KnowledgeError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        // 外键必须显式打开：SQLite 默认不执行 REFERENCES，删来源就不会级联。
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        // WAL 下 NORMAL 足够安全（崩溃最多丢最后一个事务），写入快得多。
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(KNOWLEDGE_BUSY_TIMEOUT);
    let pool = SqlitePoolOptions::new()
        .max_connections(KNOWLEDGE_POOL_MAX_CONNECTIONS)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// 默认数据库路径：环境变量 → 平台数据目录 → 临时目录兜底。
///
/// 兜底到临时目录是最后手段：无法确定用户数据目录时仍然能建库，
/// 代价是重启后可能丢失（索引本身可重建，可接受）。
pub fn default_database_path() -> PathBuf {
    if let Some(overridden) = std::env::var_os(KNOWLEDGE_DB_ENV) {
        let raw = PathBuf::from(overridden);
        if !raw.as_os_str().is_empty() {
            return raw;
        }
    }
    let base = platform_data_dir().unwrap_or_else(std::env::temp_dir);
    base.join(KNOWLEDGE_VENDOR_DIR).join(KNOWLEDGE_AI_DIR).join(KNOWLEDGE_DB_FILE)
}

/// 平台本地数据目录；取不到时返回 `None` 交给上层兜底。
fn platform_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // Windows 约定：先看 LOCALAPPDATA，其次用 USERPROFILE 拼默认位置。
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return Some(PathBuf::from(local));
        }
        let profile = std::env::var_os("USERPROFILE")?;
        Some(PathBuf::from(profile).join("AppData").join("Local"))
    }
    #[cfg(not(windows))]
    {
        // XDG 规范：$XDG_DATA_HOME，缺省 ~/.local/share。
        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            let path = PathBuf::from(data);
            if !path.as_os_str().is_empty() {
                return Some(path);
            }
        }
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join(".local").join("share"))
    }
}

/// Unix 下把目录收紧到 `0o700`：索引里可能有源码片段，不能让同机其他用户读。
#[cfg(unix)]
fn harden_directory(dir: &Path) -> Result<(), KnowledgeError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// 非 Unix 平台不做权限动作，只留日志：Windows ACL 由安装器/用户目录继承决定。
#[cfg(not(unix))]
fn harden_directory(_dir: &Path) -> Result<(), KnowledgeError> {
    Ok(())
}

/// Unix 下把库文件收紧到 `0o600`。
#[cfg(unix)]
fn harden_file(path: &Path) -> Result<(), KnowledgeError> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// 非 Unix 平台：文件权限沿用创建时的默认值（用户目录已隔离）。
#[cfg(not(unix))]
fn harden_file(_path: &Path) -> Result<(), KnowledgeError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::kb::schema::table_names;

    /// 打开临时库应自动建表，重复打开不应重复迁移。
    #[tokio::test]
    async fn open_creates_schema_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("knowledge.db");
        let store = KnowledgeStore::open(&path).await.expect("首次打开");
        assert!(path.exists(), "库文件应已创建");
        let tables = table_names(store.pool()).await.expect("读表名");
        assert!(tables.contains("kb_source"));
        assert!(tables.contains("kb_chunk_fts"));
        let second = store.migrate().await.expect("重复迁移");
        assert!(second.applied.is_empty(), "已是最新版本时不应再执行");
        drop(store);
        let reopened = KnowledgeStore::open(&path).await.expect("再次打开");
        assert_eq!(reopened.path(), path.as_path());
    }

    /// 默认路径应以 `smartlink/ai/knowledge.db` 结尾。
    #[test]
    fn default_path_ends_with_expected_segments() {
        let path = default_database_path();
        assert!(path.ends_with(KNOWLEDGE_DB_FILE));
        assert!(path.to_string_lossy().contains(KNOWLEDGE_VENDOR_DIR));
    }
}
