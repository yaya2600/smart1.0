//! In-memory download tracking for the Beacon/filesystem download sub-protocol.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};

use super::CommandDispatchError;

/// 由单次下载上限推导全局限额时使用的倍数（4 倍）。
pub const DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER: usize = 4;

/// 落盘临时文件名序号：同一毫秒内并发打开下载时保证路径唯一。
static SPOOL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 默认下载暂存目录名，位于系统临时目录下。
const SPOOL_DIR_NAME: &str = "red-cell-download-spool";

/// Maximum number of simultaneous in-progress downloads tracked per agent.
/// A compromised agent can send unlimited Download mode=0 (start) packets, each consuming heap
/// memory before any byte-level cap activates. This count cap closes that gap.
pub(super) const MAX_CONCURRENT_DOWNLOADS_PER_AGENT: usize = 32;

/// Tracks in-flight file downloads buffered in memory until completion.
#[derive(Clone, Debug)]
pub struct DownloadTracker {
    /// 单个下载允许的最大字节数；超过即拒绝，避免目标机异常回传无限数据。
    pub max_download_bytes: usize,
    /// 所有并发下载合计允许的最大字节数。
    pub max_total_download_bytes: usize,
    /// 每个 agent 同时进行的下载数上限。
    pub max_concurrent_downloads_per_agent: usize,
    /// 下载内容落盘目录；下载完成后由 `persist_download` 移入 loot 存储。
    spool_dir: PathBuf,
    inner: Arc<RwLock<DownloadTrackerState>>,
}

#[derive(Debug, Default)]
struct DownloadTrackerState {
    downloads: HashMap<(u32, u32), TrackedDownload>,
    total_buffered_bytes: usize,
    /// 每个下载一把写闸，保证「改元数据 + 追加落盘」对同一文件串行执行；
    /// finish / drain 也先拿这把闸，从而能等到在途写入落定后再摘会话。
    write_gates: HashMap<(u32, u32), Arc<Mutex<()>>>,
}

#[derive(Clone, Debug)]
struct TrackedDownload {
    state: DownloadState,
}

/// State for a single in-progress file download.
///
/// 内容直接写进 `spool_path`，内存里只保留元数据；
/// 这样 GB 级下载不会因为一次 `Vec<u8>` 扩容而撑爆 teamserver。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadState {
    /// 触发本次下载的请求 id。
    pub request_id: u32,
    /// open 回调时快照的任务标识。
    ///
    /// close / cancel / fail 对齐传输历史行时用它，不再按当时的 request_id 重算：
    /// HTTP（open）与 KCP 2515（chunk/close）两条回落路径的 request_id 不同，
    /// 按回调里的 request_id 重算会得到合成值，起始行因此永远停在 running。
    pub task_id: String,
    /// 目标机上的原始路径。
    pub remote_path: String,
    /// agent 在 open 包里声明的文件大小；可能为 0（未知）。
    pub expected_size: u64,
    /// 已写入暂存文件的字节数。
    pub received_bytes: u64,
    /// 暂存文件绝对路径；完成时由 `persist_download` 接管。
    pub spool_path: PathBuf,
    /// 开始时间（UTC RFC 3339）。
    pub started_at: String,
}

impl DownloadTracker {
    pub fn new(max_download_bytes: usize) -> Self {
        let max_total_download_bytes = max_download_bytes
            .saturating_mul(DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER)
            .max(max_download_bytes);
        Self::with_limits(max_download_bytes, max_total_download_bytes)
    }

    pub fn from_max_download_bytes(max_download_bytes: u64) -> Self {
        let max_download_bytes = match usize::try_from(max_download_bytes) {
            Ok(value) => value,
            Err(_) => usize::MAX,
        };
        Self::new(max_download_bytes)
    }

    pub fn with_limits(max_download_bytes: usize, max_total_download_bytes: usize) -> Self {
        Self {
            max_download_bytes,
            max_total_download_bytes: max_total_download_bytes.max(max_download_bytes),
            max_concurrent_downloads_per_agent: MAX_CONCURRENT_DOWNLOADS_PER_AGENT,
            spool_dir: std::env::temp_dir().join(SPOOL_DIR_NAME),
            inner: Arc::new(RwLock::new(DownloadTrackerState::default())),
        }
    }

    /// 为一次下载生成唯一暂存路径。
    fn spool_path(&self, agent_id: u32, file_id: u32) -> PathBuf {
        let sequence = SPOOL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        self.spool_dir
            .join(format!("download-{agent_id:08X}-{file_id:08X}-{nanos}-{sequence}.part"))
    }

    /// Return the per-download in-memory cap used by this tracker.
    pub fn max_download_bytes(&self) -> usize {
        self.max_download_bytes
    }

    /// Return the aggregate in-memory cap across all active downloads.
    pub fn max_total_download_bytes(&self) -> usize {
        self.max_total_download_bytes
    }

    /// Return the per-agent concurrent download limit.
    pub fn max_concurrent_downloads_per_agent(&self) -> usize {
        self.max_concurrent_downloads_per_agent
    }

    /// Override the per-agent concurrent download limit.
    ///
    /// Must be called before any downloads are tracked.
    #[must_use]
    pub fn with_max_concurrent_per_agent(mut self, limit: usize) -> Self {
        self.max_concurrent_downloads_per_agent = limit;
        self
    }

    /// Override the aggregate in-memory cap across all active downloads.
    ///
    /// The value is clamped to at least `max_download_bytes` so a single
    /// download can always make progress up to its per-download limit.
    /// Must be called before any downloads are tracked.
    #[must_use]
    pub fn with_max_aggregate_bytes(mut self, limit: usize) -> Self {
        self.max_total_download_bytes = limit.max(self.max_download_bytes);
        self
    }

    pub(super) async fn start(
        &self,
        agent_id: u32,
        file_id: u32,
        mut state: DownloadState,
    ) -> Result<(), CommandDispatchError> {
        // C4：先循环排空同 (agent, file) 旧会话（防 TOCTOU 竞态），再预检并发上限，
        // 避免超限时先在磁盘留下孤儿 `.part` 文件。
        loop {
            let existing_gate = self.gate_of(agent_id, file_id).await;
            let Some(gate) = existing_gate else {
                break;
            };
            let _guard = gate.lock().await;
            let mut tracker = self.inner.write().await;
            let replaced = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(replaced) = replaced {
                let _ = tokio::fs::remove_file(replaced.spool_path).await;
            }
        }
        {
            let tracker = self.inner.read().await;
            let active = tracker.downloads.keys().filter(|(aid, _)| *aid == agent_id).count();
            if active >= self.max_concurrent_downloads_per_agent {
                return Err(CommandDispatchError::DownloadConcurrentLimitExceeded {
                    agent_id,
                    file_id,
                    max_concurrent: self.max_concurrent_downloads_per_agent,
                });
            }
        }

        // 创建暂存文件后再登记会话：落盘失败时直接拒绝，避免半初始化状态。
        tokio::fs::create_dir_all(&self.spool_dir).await.map_err(|error| {
            CommandDispatchError::DownloadSpool {
                agent_id,
                file_id,
                message: format!("create spool dir {}: {error}", self.spool_dir.display()),
            }
        })?;
        state.spool_path = self.spool_path(agent_id, file_id);
        tokio::fs::write(&state.spool_path, []).await.map_err(|error| {
            CommandDispatchError::DownloadSpool {
                agent_id,
                file_id,
                message: format!("create spool file {}: {error}", state.spool_path.display()),
            }
        })?;

        // 写锁内复查并发上限与同 key 竞态（C4）：若并发期间挤入新会话导致超限，立即删除刚建的 .part。
        let mut tracker = self.inner.write().await;
        if let Some(replaced) = self.remove_locked(&mut tracker, agent_id, file_id)
            && replaced.spool_path != state.spool_path
        {
            let _ = tokio::fs::remove_file(replaced.spool_path).await;
        }
        let active = tracker.downloads.keys().filter(|(aid, _)| *aid == agent_id).count();
        if active >= self.max_concurrent_downloads_per_agent {
            drop(tracker);
            let _ = tokio::fs::remove_file(&state.spool_path).await;
            return Err(CommandDispatchError::DownloadConcurrentLimitExceeded {
                agent_id,
                file_id,
                max_concurrent: self.max_concurrent_downloads_per_agent,
            });
        }
        tracker.downloads.insert((agent_id, file_id), TrackedDownload { state });
        tracker.write_gates.insert((agent_id, file_id), Arc::new(Mutex::new(())));
        Ok(())
    }

    pub(super) async fn append(
        &self,
        agent_id: u32,
        file_id: u32,
        chunk: &[u8],
    ) -> Result<DownloadState, CommandDispatchError> {
        let gate = self.gate_of(agent_id, file_id).await.ok_or_else(|| {
            CommandDispatchError::InvalidCallbackPayload {
                command_id: 0,
                message: format!(
                    "download 0x{file_id:08X} for agent 0x{agent_id:08X} was not opened"
                ),
            }
        })?;
        // 同一文件的所有 chunk 在这把闸上排队：改元数据和落盘对同一文件必须串行，
        // 否则两次并发 append 可能以相反的次序写进文件。
        let _guard = gate.lock().await;
        let mut tracker = self.inner.write().await;
        let Some(current_len) = tracker
            .downloads
            .get(&(agent_id, file_id))
            .map(|download| download.state.received_bytes)
        else {
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: 0,
                message: format!(
                    "download 0x{file_id:08X} for agent 0x{agent_id:08X} was not opened"
                ),
            });
        };
        let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let Some(next_len) = current_len.checked_add(chunk_len) else {
            let removed = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(removed) = removed {
                let _ = tokio::fs::remove_file(removed.spool_path).await;
            }
            return Err(CommandDispatchError::DownloadTooLarge {
                agent_id,
                file_id,
                max_download_bytes: self.max_download_bytes,
            });
        };
        if next_len > self.max_download_bytes as u64 {
            let removed = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(removed) = removed {
                let _ = tokio::fs::remove_file(removed.spool_path).await;
            }
            return Err(CommandDispatchError::DownloadTooLarge {
                agent_id,
                file_id,
                max_download_bytes: self.max_download_bytes,
            });
        }
        let Some(next_total) = tracker.total_buffered_bytes.checked_add(chunk.len()) else {
            let removed = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(removed) = removed {
                let _ = tokio::fs::remove_file(removed.spool_path).await;
            }
            return Err(CommandDispatchError::DownloadAggregateTooLarge {
                agent_id,
                file_id,
                max_total_download_bytes: self.max_total_download_bytes,
            });
        };
        if next_total > self.max_total_download_bytes {
            let removed = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(removed) = removed {
                let _ = tokio::fs::remove_file(removed.spool_path).await;
            }
            return Err(CommandDispatchError::DownloadAggregateTooLarge {
                agent_id,
                file_id,
                max_total_download_bytes: self.max_total_download_bytes,
            });
        }
        let Some(download) = tracker.downloads.get_mut(&(agent_id, file_id)) else {
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: 0,
                message: format!(
                    "download 0x{file_id:08X} for agent 0x{agent_id:08X} was not opened"
                ),
            });
        };
        let spool_path = download.state.spool_path.clone();
        download.state.received_bytes = next_len;
        let updated = download.state.clone();
        tracker.total_buffered_bytes = next_total;
        // 限额检查与元数据更新到此结束，写盘挪到锁外：全局下载表的写锁只用来守
        // 跨会话的合计额度，不能为了等一次磁盘落盘把其它 agent 的 chunk 全堵住。
        // 同一文件的写入顺序由上面的 per-download 写闸保证。
        drop(tracker);
        if let Err(message) = append_to_spool(&spool_path, chunk).await {
            let mut tracker = self.inner.write().await;
            let removed = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(removed) = removed {
                let _ = tokio::fs::remove_file(removed.spool_path).await;
            }
            return Err(CommandDispatchError::DownloadSpool { agent_id, file_id, message });
        }
        // 落盘期间会话可能已被 finish/drain/同 key 替换（C4）：校验仍存在且 spool_path 一致，
        // 否则补删残留 .part 避免孤儿文件堆积。
        let still_same_spool = self
            .inner
            .read()
            .await
            .downloads
            .get(&(agent_id, file_id))
            .is_some_and(|tracked| tracked.state.spool_path == spool_path);
        if !still_same_spool {
            let _ = tokio::fs::remove_file(&spool_path).await;
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: 0,
                message: format!(
                    "download 0x{file_id:08X} for agent 0x{agent_id:08X} 在 chunk 落盘期间已被结束或替换"
                ),
            });
        }
        Ok(updated)
    }

    pub(super) async fn finish(&self, agent_id: u32, file_id: u32) -> Option<DownloadState> {
        // 先等在途 chunk 落盘结束再摘会话，保证交给 persist 的文件不会缺尾巴。
        let gate = self.gate_of(agent_id, file_id).await?;
        let _guard = gate.lock().await;
        let mut tracker = self.inner.write().await;
        self.remove_locked(&mut tracker, agent_id, file_id)
    }

    /// 取消并摘除一条下载会话，同时删除磁盘上的 `.part` 暂存文件（C4）。
    pub(super) async fn cancel_and_remove(
        &self,
        agent_id: u32,
        file_id: u32,
    ) -> Option<DownloadState> {
        let removed = self.finish(agent_id, file_id).await?;
        let _ = tokio::fs::remove_file(&removed.spool_path).await;
        Some(removed)
    }

    pub async fn drain_agent(&self, agent_id: u32) -> usize {
        let file_ids = {
            let tracker = self.inner.read().await;
            tracker
                .downloads
                .keys()
                .filter_map(|(download_agent_id, file_id)| {
                    (*download_agent_id == agent_id).then_some(*file_id)
                })
                .collect::<Vec<_>>()
        };

        let mut removed_states = Vec::new();
        for file_id in file_ids {
            // 逐个文件等写闸：agent 掉线时也要保证已到的 chunk 先落完再丢会话。
            let gate = self.gate_of(agent_id, file_id).await;
            let guard = match gate.as_ref() {
                Some(gate) => Some(gate.lock().await),
                None => None,
            };
            let mut tracker = self.inner.write().await;
            if let Some(state) = self.remove_locked(&mut tracker, agent_id, file_id) {
                removed_states.push(state);
            }
            drop(tracker);
            drop(guard);
        }
        let removed = removed_states.len();
        for state in removed_states {
            let _ = tokio::fs::remove_file(state.spool_path).await;
        }

        removed
    }

    pub(super) async fn active_for_agent(&self, agent_id: u32) -> Vec<(u32, DownloadState)> {
        let tracker = self.inner.read().await;
        let mut downloads = tracker
            .downloads
            .iter()
            .filter_map(|((download_agent_id, file_id), download)| {
                (*download_agent_id == agent_id).then_some((*file_id, download.state.clone()))
            })
            .collect::<Vec<_>>();
        downloads.sort_by_key(|(file_id, _)| *file_id);
        downloads
    }

    /// 读取当前会话快照；条目不存在时返回 None。
    ///
    /// chunk 失败路径会先把会话从 tracker 摘掉，调用方必须在 append 之前取，
    /// 否则拿不到 open 时快照的 task_id。
    pub(super) async fn state_of(&self, agent_id: u32, file_id: u32) -> Option<DownloadState> {
        let tracker = self.inner.read().await;
        tracker.downloads.get(&(agent_id, file_id)).map(|download| download.state.clone())
    }

    /// 取出指定下载的写闸；调用方必须在释放全局表锁之后再 await 它。
    async fn gate_of(&self, agent_id: u32, file_id: u32) -> Option<Arc<Mutex<()>>> {
        self.inner.read().await.write_gates.get(&(agent_id, file_id)).cloned()
    }

    fn remove_locked(
        &self,
        tracker: &mut DownloadTrackerState,
        agent_id: u32,
        file_id: u32,
    ) -> Option<DownloadState> {
        let removed = tracker.downloads.remove(&(agent_id, file_id))?;
        tracker.write_gates.remove(&(agent_id, file_id));
        tracker.total_buffered_bytes = tracker
            .total_buffered_bytes
            .saturating_sub(usize::try_from(removed.state.received_bytes).unwrap_or(usize::MAX));
        Some(removed.state)
    }

    #[cfg(test)]
    pub(super) async fn buffered_bytes(&self) -> usize {
        self.inner.read().await.total_buffered_bytes
    }

    #[cfg(test)]
    pub(super) async fn gate_count(&self) -> usize {
        self.inner.read().await.write_gates.len()
    }
}

/// 把一段下载数据追加到暂存文件；错误信息带上路径，方便排查磁盘/权限问题。
async fn append_to_spool(spool_path: &std::path::Path, chunk: &[u8]) -> Result<(), String> {
    let mut file = tokio::fs::OpenOptions::new()
        .append(true)
        .open(spool_path)
        .await
        .map_err(|error| format!("open spool file {}: {error}", spool_path.display()))?;
    file.write_all(chunk)
        .await
        .map_err(|error| format!("write spool file {}: {error}", spool_path.display()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dummy_state(file_id: u32) -> DownloadState {
        DownloadState {
            request_id: file_id,
            task_id: format!("task-{file_id}"),
            remote_path: format!("/tmp/file-{file_id}.bin"),
            expected_size: 16,
            received_bytes: 0,
            spool_path: PathBuf::new(),
            started_at: "2026-11-30T00:00:00Z".to_owned(),
        }
    }

    /// C4：并发上限拒绝新下载时，不得在磁盘上留下孤儿 `.part` 文件；
    /// `cancel_and_remove` 也必须连带删除 `.part` 暂存文件。
    #[tokio::test]
    async fn c4_concurrent_limit_and_cancel_leave_no_orphan_part_files() {
        let dir =
            std::env::temp_dir().join(format!("smartlink-dl-c4-{}", uuid::Uuid::new_v4().simple()));
        let mut tracker = DownloadTracker::with_limits(1024, 4096).with_max_concurrent_per_agent(1);
        tracker.spool_dir = dir.clone();
        let agent = 0x1122_3344;

        tracker.start(agent, 1, dummy_state(1)).await.expect("第一条下载应成功");
        let first_part = tracker.state_of(agent, 1).await.expect("应存在").spool_path;
        assert!(first_part.exists(), "第一条下载应创建 .part 文件");

        let err =
            tracker.start(agent, 2, dummy_state(2)).await.expect_err("超过单 agent 上限应拒收");
        assert!(matches!(err, CommandDispatchError::DownloadConcurrentLimitExceeded { .. }));
        let count_after_reject =
            std::fs::read_dir(&dir).expect("读取暂存目录").filter_map(Result::ok).count();
        assert_eq!(count_after_reject, 1, "并发超限绝不能留下孤儿 .part 文件");

        let removed = tracker.cancel_and_remove(agent, 1).await.expect("应移除第一条下载");
        assert!(!removed.spool_path.exists(), "cancel_and_remove 必须删除 .part 暂存文件");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
