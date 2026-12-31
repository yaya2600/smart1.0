//! Hot-backup tooling for the Red Cell teamserver SQLite database.
//!
//! [`DatabaseBackupScheduler`] spawns a background Tokio task that calls
//! [`Database::backup`] at a configurable interval, naming each snapshot
//! `red-cell-YYYYMMDD-HHMMSS.db` in the directory provided in the profile.
//!
//! [`Database::backup`] uses `VACUUM INTO` which is safe to call against a
//! live WAL-mode database and never locks writers or readers.

use std::path::{Path, PathBuf};
use std::time::Duration;

use time::OffsetDateTime;
use time::format_description::FormatItem;
use time::macros::format_description;
use tracing::{error, info, warn};

use super::{Database, TeamserverError};

/// Default backup interval: 1 hour.
pub const DEFAULT_BACKUP_INTERVAL_SECS: u64 = 3600;

/// 默认保留的最近备份份数：24 份按小时备份约覆盖一天，避免备份目录无限增长。
const DEFAULT_BACKUP_RETENTION_FILES: usize = 24;

/// 备份文件前缀与扩展名：清理旧备份时只认这两者，不碰备份目录里的其他文件。
const BACKUP_FILE_PREFIX: &str = "red-cell-";
/// 备份文件扩展名。
const BACKUP_FILE_SUFFIX: &str = ".db";

/// Format description used to build snapshot filenames.
///
/// Output: `YYYYMMDD-HHMMSS`
static BACKUP_TS_FORMAT: &[FormatItem<'_>] =
    format_description!("[year][month][day]-[hour][minute][second]");

impl Database {
    /// Create a hot backup of the current database at `dest`.
    ///
    /// Uses `VACUUM INTO` which works safely against a live WAL-mode SQLite
    /// database without acquiring an exclusive write lock.
    ///
    /// # Errors
    ///
    /// Returns [`TeamserverError::Database`] if the `VACUUM INTO` statement
    /// fails (e.g. the destination directory does not exist).
    pub async fn backup(&self, dest: &Path) -> Result<(), TeamserverError> {
        let dest_str = dest
            .to_str()
            .ok_or_else(|| TeamserverError::InvalidDatabasePath { path: dest.to_path_buf() })?;
        // VACUUM INTO creates a compacted copy at the given path.  It works
        // on live WAL-mode databases and does not require an exclusive lock.
        sqlx::query(&format!("VACUUM INTO '{}'", dest_str.replace('\'', "''")))
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// Handle returned by [`DatabaseBackupScheduler::spawn`].
///
/// Dropping the handle aborts the background scheduler task.
pub struct DatabaseBackupScheduler {
    handle: tokio::task::JoinHandle<()>,
}

impl DatabaseBackupScheduler {
    /// Spawn the backup-scheduler background task.
    ///
    /// * `database`  — database handle used to issue `VACUUM INTO`.
    /// * `backup_dir` — directory where snapshot files are written.
    /// * `interval`   — time between consecutive snapshots.
    pub fn spawn(database: Database, backup_dir: PathBuf, interval: Duration) -> Self {
        // `tokio::time::interval` 对 0 周期会 panic：配置异常时回落默认间隔并告警。
        let interval = if interval.is_zero() {
            warn!(
                default_secs = DEFAULT_BACKUP_INTERVAL_SECS,
                "数据库备份间隔为 0，已回落到默认间隔"
            );
            Duration::from_secs(DEFAULT_BACKUP_INTERVAL_SECS)
        } else {
            interval
        };
        let handle = tokio::spawn(run_backup_scheduler(database, backup_dir, interval));
        Self { handle }
    }

    /// Abort the background task and await its completion.
    pub async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

impl std::fmt::Debug for DatabaseBackupScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseBackupScheduler").finish_non_exhaustive()
    }
}

async fn run_backup_scheduler(database: Database, backup_dir: PathBuf, interval: Duration) {
    let mut ticker = tokio::time::interval(interval);
    // Skip the first immediate tick so the first backup fires after one full interval.
    ticker.tick().await;

    loop {
        ticker.tick().await;
        match snapshot_path(&backup_dir) {
            Ok(dest) => {
                info!(path = %dest.display(), "starting database hot backup");
                match database.backup(&dest).await {
                    Ok(()) => {
                        info!(path = %dest.display(), "database hot backup completed");
                        prune_old_backups(&backup_dir, DEFAULT_BACKUP_RETENTION_FILES).await;
                    }
                    Err(err) => {
                        error!(%err, path = %dest.display(), "database hot backup failed");
                    }
                }
            }
            Err(err) => {
                warn!(%err, "failed to build backup snapshot path — skipping this backup cycle");
            }
        }
    }
}

/// 只保留最近 `keep` 份自动备份：按文件名（时间戳）升序删除更早的备份。
///
/// 名字格式固定为 `red-cell-YYYYMMDD-HHMMSS.db`，词法排序即时间顺序；
/// 目录读取或删除失败只告警，不打断备份调度器。
async fn prune_old_backups(backup_dir: &Path, keep: usize) {
    let mut entries = match tokio::fs::read_dir(backup_dir).await {
        Ok(entries) => entries,
        Err(err) => {
            warn!(dir = %backup_dir.display(), %err, "读取数据库备份目录失败，跳过旧备份清理");
            return;
        }
    };
    let mut names = Vec::new();
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(err) => {
                warn!(dir = %backup_dir.display(), %err, "遍历数据库备份目录中断，跳过本轮清理");
                return;
            }
        };
        let metadata = match entry.metadata().await {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => continue,
        };
        let _ = metadata;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(BACKUP_FILE_PREFIX) && name.ends_with(BACKUP_FILE_SUFFIX) {
            names.push(name);
        }
    }
    names.sort_unstable();
    if names.len() <= keep {
        return;
    }
    let remove_count = names.len().saturating_sub(keep);
    for name in names.into_iter().take(remove_count) {
        let path = backup_dir.join(&name);
        if let Err(err) = tokio::fs::remove_file(&path).await {
            warn!(path = %path.display(), %err, "清理旧数据库备份失败");
        }
    }
}

/// Build a snapshot path of the form `<backup_dir>/red-cell-YYYYMMDD-HHMMSS.db`.
pub fn snapshot_path(backup_dir: &Path) -> Result<PathBuf, time::error::Format> {
    let now = OffsetDateTime::now_utc();
    let ts = now.format(BACKUP_TS_FORMAT)?;
    Ok(backup_dir.join(format!("{BACKUP_FILE_PREFIX}{ts}{BACKUP_FILE_SUFFIX}")))
}

#[cfg(test)]
mod tests {
    use super::snapshot_path;
    use std::path::Path;

    #[test]
    fn snapshot_path_has_correct_prefix_and_extension() {
        let dir = Path::new("/var/backups/red-cell");
        let path = snapshot_path(dir).expect("format should succeed");

        let name = path.file_name().and_then(|n| n.to_str()).expect("name must be UTF-8");
        assert!(
            name.starts_with("red-cell-"),
            "backup file should start with 'red-cell-', got: {name}"
        );
        assert!(name.ends_with(".db"), "backup file should end with '.db', got: {name}");
        // Timestamp portion is 15 chars: YYYYMMDD-HHMMSS
        let ts_part = name.strip_prefix("red-cell-").and_then(|s| s.strip_suffix(".db")).unwrap();
        assert_eq!(ts_part.len(), 15, "timestamp portion should be 15 chars, got: {ts_part}");
        // Basic sanity: all digits or a single '-'
        assert!(
            ts_part.chars().all(|c| c.is_ascii_digit() || c == '-'),
            "timestamp should contain only digits and '-', got: {ts_part}"
        );
    }

    #[test]
    fn snapshot_path_is_inside_provided_directory() {
        let dir = Path::new("/some/dir");
        let path = snapshot_path(dir).expect("format should succeed");
        assert_eq!(path.parent(), Some(dir));
    }

    #[tokio::test]
    async fn backup_writes_readable_sqlite_file() {
        use super::super::Database;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("temp dir");
        let db_path = tmp.path().join("test.sqlite");
        let db = Database::connect(&db_path).await.expect("db should open");

        let backup_path = tmp.path().join("backup.db");
        db.backup(&backup_path).await.expect("backup should succeed");

        assert!(backup_path.exists(), "backup file should exist after VACUUM INTO");
        assert!(backup_path.metadata().map(|m| m.len() > 0).unwrap_or(false));
    }

    #[tokio::test]
    async fn backup_returns_error_for_nonexistent_directory() {
        use super::super::Database;
        use std::path::PathBuf;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("temp dir");
        let db_path = tmp.path().join("test.sqlite");
        let db = Database::connect(&db_path).await.expect("db should open");

        let bad_dest = PathBuf::from("/nonexistent/dir/backup.db");
        assert!(db.backup(&bad_dest).await.is_err(), "backup to missing dir should fail");
    }

    /// Verify the scheduler creates at least one backup file within the interval.
    #[tokio::test]
    async fn scheduler_creates_snapshot_on_interval() {
        use super::super::Database;
        use super::DatabaseBackupScheduler;
        use std::time::Duration;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("temp dir");
        let db_path = tmp.path().join("sched-test.sqlite");
        let db = Database::connect(&db_path).await.expect("db should open");

        let backup_dir = tmp.path().join("backups");
        std::fs::create_dir_all(&backup_dir).expect("create backup dir");

        // Very short interval so the test completes quickly.
        let scheduler =
            DatabaseBackupScheduler::spawn(db, backup_dir.clone(), Duration::from_millis(50));

        // Poll until at least one non-empty backup file appears, with a generous timeout
        // to avoid flakiness under CI load.
        let found = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let has_nonempty_backup = std::fs::read_dir(&backup_dir)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok())
                    .filter(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with("red-cell-") && n.ends_with(".db"))
                    })
                    .any(|e| e.metadata().is_ok_and(|m| m.len() > 0));

                if has_nonempty_backup {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;

        scheduler.stop().await;

        assert!(found.is_ok(), "timed out waiting for a non-empty backup snapshot");

        // Verify all backup files are non-empty.
        let entries: Vec<_> = std::fs::read_dir(&backup_dir)
            .expect("read backup dir")
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("red-cell-") && n.ends_with(".db"))
            })
            .collect();

        assert!(!entries.is_empty(), "scheduler should have created at least one backup snapshot");

        for entry in &entries {
            let size = entry.metadata().expect("metadata").len();
            assert!(size > 0, "backup file should be non-empty: {:?}", entry.path());
        }
    }

    /// Verify that backup files created by the scheduler are valid SQLite databases
    /// that can be opened and queried.
    #[tokio::test]
    async fn backup_snapshot_is_valid_sqlite() {
        use super::super::Database;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("temp dir");
        let db_path = tmp.path().join("valid-test.sqlite");
        let db = Database::connect(&db_path).await.expect("db should open");

        // 写入一张临时探针表，确保备份文件里有可校验的业务数据。
        sqlx::query("CREATE TABLE backup_probe (id INTEGER PRIMARY KEY, note TEXT NOT NULL)")
            .execute(db.pool())
            .await
            .expect("create probe table");
        sqlx::query("INSERT INTO backup_probe (note) VALUES ('marker')")
            .execute(db.pool())
            .await
            .expect("insert probe row");

        let backup_path = tmp.path().join("valid-backup.db");
        db.backup(&backup_path).await.expect("backup should succeed");

        // 重新打开备份文件，确认探针表数据确实随备份落盘。
        let backup_db = Database::connect(&backup_path).await.expect("open backup");
        let note: String = sqlx::query_scalar("SELECT note FROM backup_probe")
            .fetch_one(backup_db.pool())
            .await
            .expect("probe row must exist in backup");
        assert_eq!(note, "marker");
    }

    /// 旧备份按时间戳清理，只保留最近 keep 份，不碰目录内其他文件。
    #[tokio::test]
    async fn prune_keeps_newest_backups() {
        use super::prune_old_backups;
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("temp dir");
        for name in [
            "red-cell-20260101-000000.db",
            "red-cell-20260102-000000.db",
            "red-cell-20260103-000000.db",
            "other.db",
        ] {
            std::fs::write(tmp.path().join(name), b"x").expect("write backup");
        }
        prune_old_backups(tmp.path(), 2).await;
        assert!(!tmp.path().join("red-cell-20260101-000000.db").exists(), "最旧备份应被清理");
        assert!(tmp.path().join("red-cell-20260102-000000.db").exists());
        assert!(tmp.path().join("red-cell-20260103-000000.db").exists());
        assert!(tmp.path().join("other.db").exists(), "目录内非备份文件不得删除");
    }
}
