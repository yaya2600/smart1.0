//! 数据库装配：打开 SQLite、启动健康监控与定期备份。
//!
//! 健康监控负责熔断与降级写入：数据库短暂不可用时业务写入先进内存队列，
//! 恢复后由监控自动回放。备份调度器只在 profile 指定了备份目录时才存在。

use std::path::Path;
use std::time::Duration;

use red_cell_common::config::Profile;
use smartlink_core::database::backup::{DEFAULT_BACKUP_INTERVAL_SECS, DatabaseBackupScheduler};
use smartlink_core::database::health::{
    DEFAULT_DEGRADED_THRESHOLD, DEFAULT_PROBE_SECS, DEFAULT_QUERY_TIMEOUT_SECS,
    DatabaseHealthMonitor,
};
use smartlink_core::database::write_queue::{DEFAULT_WRITE_QUEUE_CAPACITY, WriteQueue};
use smartlink_core::database::{Database, DbMasterKey};
use smartlink_core::events::EventBus;
use smartlink_core::preflight;
use tracing::info;

use super::BootError;

/// 跑启动前自检并打开数据库。
///
/// 自检必须先于连接：磁盘空间、目录权限、密钥格式有问题时应在动数据库文件之前失败。
pub(super) async fn open(
    profile: &Profile,
    database_path: &Path,
    master_key: DbMasterKey,
) -> Result<Database, BootError> {
    preflight::run(profile, &master_key, database_path)?;
    Database::connect_with_master_key(database_path, master_key).await.map_err(BootError::Database)
}

/// 建立降级写入队列并启动数据库健康监控。
///
/// 返回写入队列供 agent 注册表共享：熔断打开时业务写入经由它排队，而不是直接失败。
pub(super) fn start_health_monitor(
    profile: &Profile,
    database: &Database,
    bus: &EventBus,
) -> (WriteQueue, DatabaseHealthMonitor) {
    let write_queue_capacity = profile
        .teamserver
        .database
        .as_ref()
        .and_then(|config| config.write_queue_capacity)
        .unwrap_or(DEFAULT_WRITE_QUEUE_CAPACITY);
    let write_queue = WriteQueue::new(write_queue_capacity);

    let db_config = profile.teamserver.database.as_ref();
    let timeout = Duration::from_secs(
        db_config
            .and_then(|config| config.query_timeout_secs)
            .unwrap_or(DEFAULT_QUERY_TIMEOUT_SECS),
    );
    let threshold = db_config
        .and_then(|config| config.degraded_threshold)
        .unwrap_or(DEFAULT_DEGRADED_THRESHOLD);
    let probe_interval = Duration::from_secs(
        db_config.and_then(|config| config.probe_secs).unwrap_or(DEFAULT_PROBE_SECS),
    );
    info!(?timeout, threshold, ?probe_interval, "启动数据库健康监控");
    let health = DatabaseHealthMonitor::spawn_with_write_queue(
        database.clone(),
        bus.clone(),
        timeout,
        threshold,
        probe_interval,
        Some(write_queue.clone()),
    );

    (write_queue, health)
}

/// 按 profile 配置启动定期备份；未配置备份目录时返回 `None`。
pub(super) fn start_backup_scheduler(
    profile: &Profile,
    database: &Database,
) -> Option<DatabaseBackupScheduler> {
    let db_config = profile.teamserver.database.as_ref();
    let dir = db_config.and_then(|config| config.backup_dir.as_deref())?;
    let backup_dir = std::path::PathBuf::from(dir);
    let interval = Duration::from_secs(
        db_config
            .and_then(|config| config.backup_interval_secs)
            .unwrap_or(DEFAULT_BACKUP_INTERVAL_SECS),
    );
    info!(dir = %backup_dir.display(), ?interval, "启动数据库备份调度器");
    Some(DatabaseBackupScheduler::spawn(database.clone(), backup_dir, interval))
}
