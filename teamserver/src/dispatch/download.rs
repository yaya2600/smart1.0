//! In-memory download tracking for the Beacon/filesystem download sub-protocol.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

use super::CommandDispatchError;

/// Multiplier applied to the per-download cap to compute the aggregate disk cap.
pub(super) const DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER: usize = 4;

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
pub(crate) struct DownloadTracker {
    /// 单个下载允许的最大字节数；超过即拒绝，避免目标机异常回传无限数据。
    pub(in crate::dispatch) max_download_bytes: usize,
    /// 所有并发下载合计允许的最大字节数。
    pub(in crate::dispatch) max_total_download_bytes: usize,
    /// 每个 agent 同时进行的下载数上限。
    pub(in crate::dispatch) max_concurrent_downloads_per_agent: usize,
    /// 下载内容落盘目录；下载完成后由 `persist_download` 移入 loot 存储。
    spool_dir: PathBuf,
    inner: Arc<RwLock<DownloadTrackerState>>,
}

#[derive(Debug, Default)]
struct DownloadTrackerState {
    downloads: HashMap<(u32, u32), TrackedDownload>,
    total_buffered_bytes: usize,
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
pub(in crate::dispatch) struct DownloadState {
    /// 触发本次下载的请求 id。
    pub(in crate::dispatch) request_id: u32,
    /// 目标机上的原始路径。
    pub(in crate::dispatch) remote_path: String,
    /// agent 在 open 包里声明的文件大小；可能为 0（未知）。
    pub(in crate::dispatch) expected_size: u64,
    /// 已写入暂存文件的字节数。
    pub(in crate::dispatch) received_bytes: u64,
    /// 暂存文件绝对路径；完成时由 `persist_download` 接管。
    pub(in crate::dispatch) spool_path: PathBuf,
    /// 开始时间（UTC RFC 3339）。
    pub(in crate::dispatch) started_at: String,
}

impl DownloadTracker {
    pub(crate) fn new(max_download_bytes: usize) -> Self {
        let max_total_download_bytes = max_download_bytes
            .saturating_mul(DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER)
            .max(max_download_bytes);
        Self::with_limits(max_download_bytes, max_total_download_bytes)
    }

    pub(crate) fn from_max_download_bytes(max_download_bytes: u64) -> Self {
        let max_download_bytes = match usize::try_from(max_download_bytes) {
            Ok(value) => value,
            Err(_) => usize::MAX,
        };
        Self::new(max_download_bytes)
    }

    pub(in crate::dispatch) fn with_limits(
        max_download_bytes: usize,
        max_total_download_bytes: usize,
    ) -> Self {
        Self {
            max_download_bytes,
            max_total_download_bytes: max_total_download_bytes.max(max_download_bytes),
            max_concurrent_downloads_per_agent: MAX_CONCURRENT_DOWNLOADS_PER_AGENT,
            spool_dir: std::env::temp_dir().join(SPOOL_DIR_NAME),
            inner: Arc::new(RwLock::new(DownloadTrackerState::default())),
        }
    }

    /// 覆盖暂存目录；测试用独立目录，避免并发测试互相干扰。
    #[must_use]
    pub(crate) fn with_spool_dir(mut self, dir: PathBuf) -> Self {
        self.spool_dir = dir;
        self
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
    pub(in crate::dispatch) fn max_download_bytes(&self) -> usize {
        self.max_download_bytes
    }

    /// Return the aggregate in-memory cap across all active downloads.
    #[cfg(test)]
    pub(crate) fn max_total_download_bytes(&self) -> usize {
        self.max_total_download_bytes
    }

    /// Return the per-agent concurrent download limit.
    #[cfg(test)]
    pub(crate) fn max_concurrent_downloads_per_agent(&self) -> usize {
        self.max_concurrent_downloads_per_agent
    }

    /// Override the per-agent concurrent download limit.
    ///
    /// Must be called before any downloads are tracked.
    #[must_use]
    pub(crate) fn with_max_concurrent_per_agent(mut self, limit: usize) -> Self {
        self.max_concurrent_downloads_per_agent = limit;
        self
    }

    /// Override the aggregate in-memory cap across all active downloads.
    ///
    /// The value is clamped to at least `max_download_bytes` so a single
    /// download can always make progress up to its per-download limit.
    /// Must be called before any downloads are tracked.
    #[must_use]
    pub(crate) fn with_max_aggregate_bytes(mut self, limit: usize) -> Self {
        self.max_total_download_bytes = limit.max(self.max_download_bytes);
        self
    }

    pub(super) async fn start(
        &self,
        agent_id: u32,
        file_id: u32,
        mut state: DownloadState,
    ) -> Result<(), CommandDispatchError> {
        // 先创建暂存文件，再登记会话：创建失败时直接拒绝，避免出现
        // 「会话存在但没有可写文件」的半初始化状态。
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

        let mut tracker = self.inner.write().await;
        // Replacing an existing entry for the same (agent, file) pair does not count against the
        // cap — remove it first so the count below reflects truly new slots being consumed.
        let replaced = self.remove_locked(&mut tracker, agent_id, file_id);
        drop(tracker);
        if let Some(replaced) = replaced {
            let _ = tokio::fs::remove_file(replaced.spool_path).await;
        }
        let mut tracker = self.inner.write().await;
        let active = tracker.downloads.keys().filter(|(aid, _)| *aid == agent_id).count();
        if active >= self.max_concurrent_downloads_per_agent {
            return Err(CommandDispatchError::DownloadConcurrentLimitExceeded {
                agent_id,
                file_id,
                max_concurrent: self.max_concurrent_downloads_per_agent,
            });
        }
        tracker.downloads.insert((agent_id, file_id), TrackedDownload { state });
        Ok(())
    }

    pub(super) async fn append(
        &self,
        agent_id: u32,
        file_id: u32,
        chunk: &[u8],
    ) -> Result<DownloadState, CommandDispatchError> {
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
        let _ = download;
        tracker.total_buffered_bytes = next_total;
        // 写盘放在更新元数据之后、释放锁之前：任何并发 append 都会被串行化，
        // 保证写入顺序与 agent 发送顺序一致。
        let mut file = match tokio::fs::OpenOptions::new().append(true).open(&spool_path).await {
            Ok(file) => file,
            Err(error) => {
                let removed = self.remove_locked(&mut tracker, agent_id, file_id);
                drop(tracker);
                if let Some(removed) = removed {
                    let _ = tokio::fs::remove_file(removed.spool_path).await;
                }
                return Err(CommandDispatchError::DownloadSpool {
                    agent_id,
                    file_id,
                    message: format!("open spool file {}: {error}", spool_path.display()),
                });
            }
        };
        if let Err(error) = file.write_all(chunk).await {
            let removed = self.remove_locked(&mut tracker, agent_id, file_id);
            drop(tracker);
            if let Some(removed) = removed {
                let _ = tokio::fs::remove_file(removed.spool_path).await;
            }
            return Err(CommandDispatchError::DownloadSpool {
                agent_id,
                file_id,
                message: format!("write spool file {}: {error}", spool_path.display()),
            });
        }
        crate::metrics::add_download_bytes(chunk.len() as u64);
        Ok(updated)
    }

    pub(super) async fn finish(&self, agent_id: u32, file_id: u32) -> Option<DownloadState> {
        let mut tracker = self.inner.write().await;
        self.remove_locked(&mut tracker, agent_id, file_id)
    }

    pub(crate) async fn drain_agent(&self, agent_id: u32) -> usize {
        let mut tracker = self.inner.write().await;
        let file_ids = tracker
            .downloads
            .keys()
            .filter_map(|(download_agent_id, file_id)| {
                (*download_agent_id == agent_id).then_some(*file_id)
            })
            .collect::<Vec<_>>();

        let mut removed_states = Vec::new();
        for file_id in file_ids {
            if let Some(state) = self.remove_locked(&mut tracker, agent_id, file_id) {
                removed_states.push(state);
            }
        }
        let removed = removed_states.len();
        drop(tracker);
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

    fn remove_locked(
        &self,
        tracker: &mut DownloadTrackerState,
        agent_id: u32,
        file_id: u32,
    ) -> Option<DownloadState> {
        let removed = tracker.downloads.remove(&(agent_id, file_id))?;
        tracker.total_buffered_bytes = tracker
            .total_buffered_bytes
            .saturating_sub(usize::try_from(removed.state.received_bytes).unwrap_or(usize::MAX));
        Some(removed.state)
    }

    #[cfg(test)]
    pub(super) async fn buffered_bytes(&self) -> usize {
        self.inner.read().await.total_buffered_bytes
    }
}
