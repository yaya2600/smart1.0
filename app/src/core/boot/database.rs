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
use smartlink_core::database::{Database, MasterKeyOrigin};
use smartlink_core::events::EventBus;
use smartlink_core::preflight;
use tracing::{info, warn};

use super::BootError;

/// 解析主密钥、迁移旧 `.key` 文件、跑自检并打开数据库。
///
/// 顺序说明：主密钥现在存在数据库自己的 `ts_settings` 表里，必须先开一次库
/// 才知道真实密钥，因此密钥往返自检只能放在开库之后；listener / TLS 校验
/// 也从库里读配置，同样在拿到连接后执行。
pub(super) async fn open(_profile: &Profile, database_path: &Path) -> Result<Database, BootError> {
    // 旧版本可能留有 `<db>.key`；先读出来，交给核心层决定用库里的还是迁移它。
    let legacy_key = super::paths::load_master_key_file(database_path)?;
    let (database, origin) = Database::connect_with_persisted_master_key(database_path, legacy_key)
        .await
        .map_err(BootError::Database)?;

    match origin {
        MasterKeyOrigin::Database => {
            info!("数据库主密钥来自 ts_settings.db.master_key");
        }
        MasterKeyOrigin::LegacyFile => {
            info!("数据库主密钥已从旧 .key 文件迁移进 ts_settings.db.master_key");
        }
        MasterKeyOrigin::Generated => {
            info!("数据库主密钥不存在，已生成新密钥并写入 ts_settings.db.master_key");
        }
    }

    // 旧文件退役：内容一致删除，不一致改名留档（由 paths 负责告警）。
    super::paths::retire_legacy_key_file(database_path, database.master_key())?;

    // preflight 读数据库里的 listener：v2 不再解析 profile，运行配置的唯一来源是库。
    let persisted_listeners = database.listeners().list().await.map_err(BootError::Database)?;
    let listener_configs: Vec<_> =
        persisted_listeners.into_iter().map(|listener| listener.config).collect();
    preflight::run(&listener_configs, database.master_key(), database_path)?;

    // 记录与文件对账：进程上次可能被强杀，删记录和删文件之间只完成了一半。
    // 放在业务启动前跑，此时本库还没人写产物，扫描结果不会和构建并发打架。
    sweep_orphan_artifacts(&database).await;

    // 审计日志 / 命令回执 / AI run 事件只增不删，启动期先按条数上限滚动裁剪，
    // 再交给 VACUUM 按碎片率回收磁盘，避免长跑数月后库无限膨胀。
    database.prune_history().await;

    // 上次运行删掉的产物与清空的 BLOB 只会变成空闲页，文件不会自动缩小。
    // 这里按碎片率决定是否整库重写一次，避免库体积越用越大。
    database.vacuum_if_fragmented().await;

    Ok(database)
}

/// 删除本库产物目录里没有任何记录引用的文件。
///
/// 只处理目录的直接子文件，不递归、不跟随符号链接；查库失败或目录读不了时
/// 整轮跳过——宁可留下垃圾，也不能在数据不完整时删文件。
async fn sweep_orphan_artifacts(database: &Database) {
    let dir = database.artifacts_dir();
    let tracked: std::collections::HashSet<String> =
        match database.payload_builds().all_artifact_paths().await {
            Ok(paths) => paths.into_iter().collect(),
            Err(error) => {
                warn!(%error, dir = %dir.display(), "读取载荷产物路径失败，跳过启动清扫");
                return;
            }
        };

    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(entries) => entries,
        // 没构建过载荷的库没有这个目录，属于正常情况。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            warn!(%error, dir = %dir.display(), "读取载荷产物目录失败，跳过启动清扫");
            return;
        }
    };

    let mut removed_files: u64 = 0;
    let mut removed_bytes: u64 = 0;
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => {
                warn!(%error, dir = %dir.display(), "遍历载荷产物目录中断，清扫提前结束");
                break;
            }
        };
        let path = entry.path();
        // DirEntry::metadata 不跟随符号链接；非普通文件（子目录、链接）一律不碰。
        let metadata = match entry.metadata().await {
            Ok(metadata) => metadata,
            Err(error) => {
                warn!(path = %path.display(), %error, "读取载荷产物元数据失败，跳过该文件");
                continue;
            }
        };
        if !metadata.is_file() {
            continue;
        }
        if tracked.contains(&path.to_string_lossy().into_owned()) {
            continue;
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {
                removed_files += 1;
                removed_bytes = removed_bytes.saturating_add(metadata.len());
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "删除孤儿载荷产物失败，保留文件待下次重试");
            }
        }
    }

    // 没有孤儿就不打日志，避免每次启动刷一条无信息量的记录。
    if removed_files > 0 {
        info!(
            removed_files,
            removed_bytes,
            dir = %dir.display(),
            "启动清扫载荷产物：删除无记录引用的文件"
        );
    }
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
