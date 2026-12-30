//! Agent job queue, queued-task snapshots, and request-context tracking.

use std::collections::HashMap;
use std::sync::Arc;

use red_cell_common::demon::DemonCommand;
use tracing::instrument;

use crate::database::TeamserverError;

use super::query::AgentKind;
use super::{AgentRegistry, MAX_JOB_QUEUE_DEPTH, MAX_REQUEST_CONTEXTS};

/// 3000 持久化命令的载荷头最小长度（method u32 + op u32）。
const PERSIST_HEADER_BYTES: usize = 8;
/// 3010 卸载命令的 flags 字段长度（u32）。
const UNINSTALL_FLAGS_BYTES: usize = 4;
/// 3010 卸载位 0：清理全部持久化落地点。
const UNINSTALL_FLAG_REMOVE_PERSISTENCE: u32 = 1 << 0;
/// 3000 安装操作码。
const PERSIST_OP_INSTALL: u32 = 0;
/// 3000 移除操作码。
const PERSIST_OP_REMOVE: u32 = 1;

/// 一条在途命令成功回包后对 agent 持久化状态的变更意图。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistenceChange {
    /// 成功安装了一种持久化方式（标准化 slug，如 `"service"` / `"cron"`）。
    Install(String),
    /// 成功移除了指定持久化方式。
    Remove(String),
    /// 成功执行了清理全部持久化（如 `CommandUninstall` 带清持久化位）。
    ClearAll,
}

/// 根据命令号、原始载荷与 Agent 家族，推导成功回包后应记录的持久化状态变更。
#[must_use]
pub fn infer_persistence_change(
    kind: AgentKind,
    command: u32,
    payload: &[u8],
) -> Option<PersistenceChange> {
    if command == u32::from(DemonCommand::CommandPersist) {
        if payload.len() < PERSIST_HEADER_BYTES {
            return None;
        }
        let method = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let op = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
        let slug = persistence_method_slug(kind, method)?;
        return match op {
            PERSIST_OP_INSTALL => Some(PersistenceChange::Install(slug.to_owned())),
            PERSIST_OP_REMOVE => Some(PersistenceChange::Remove(slug.to_owned())),
            _ => None,
        };
    }
    if command == u32::from(DemonCommand::CommandUninstall) {
        // 3010 载荷为空或不足 4 字节时 Agent 按默认掩码执行（含清持久化）。
        let flags = if payload.len() >= UNINSTALL_FLAGS_BYTES {
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
        } else {
            UNINSTALL_FLAG_REMOVE_PERSISTENCE
        };
        if (flags & UNINSTALL_FLAG_REMOVE_PERSISTENCE) != 0 {
            return Some(PersistenceChange::ClearAll);
        }
    }
    None
}

/// 把 Agent 家族与 3000 命令里的数字 method 映射成统一持久化 slug。
fn persistence_method_slug(kind: AgentKind, method: u32) -> Option<&'static str> {
    match kind {
        AgentKind::Phantom => match method {
            1 => Some("cron"),
            2 => Some("systemd_user"),
            3 => Some("shell_rc"),
            _ => None,
        },
        AgentKind::Specter => match method {
            1 => Some("run_key"),
            2 => Some("startup"),
            3 => Some("ps_profile"),
            4 => Some("schtask_user"),
            5 => Some("schtask_system"),
            6 => Some("service"),
            7 => Some("com_hijack"),
            _ => None,
        },
        AgentKind::Demon | AgentKind::Archon => None,
    }
}

/// Queued agent task payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Job {
    /// Havoc/Demon command identifier.
    pub command: u32,
    /// Teamserver request identifier.
    pub request_id: u32,
    /// Serialized task payload sent to the agent.
    pub payload: Vec<u8>,
    /// Operator command line associated with the task, when available.
    pub command_line: String,
    /// Stable task identifier used for operator correlation.
    pub task_id: String,
    /// Timestamp string recording when the job was queued.
    pub created_at: String,
    /// Operator username that queued the task, when available.
    pub operator: String,
}

/// Task metadata retained for correlating callbacks with the originating request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobContext {
    /// Teamserver request identifier.
    pub request_id: u32,
    /// Operator command line associated with the task.
    pub command_line: String,
    /// Stable task identifier used for operator correlation.
    pub task_id: String,
    /// Timestamp string recording when the job was queued.
    pub created_at: String,
    /// Operator username that queued the task, when available.
    pub operator: String,
    /// 成功回包时要同步到 `ts_agents.persistence` 的状态变更（仅 3000/3010 命令有值）。
    pub persist_change: Option<PersistenceChange>,
}

/// Snapshot entry describing a queued job and the agent it targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedJob {
    /// Agent identifier the job is queued for.
    pub agent_id: u32,
    /// Queued job payload and metadata.
    pub job: Job,
}

impl AgentRegistry {
    /// Append a job to an agent's task queue.
    #[instrument(skip(self, job), fields(agent_id = format_args!("0x{:08X}", agent_id), command = job.command, request_id = job.request_id))]
    pub async fn enqueue_job(&self, agent_id: u32, job: Job) -> Result<(), TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let kind = self.agent_kind(agent_id).await.unwrap_or(AgentKind::Specter);
        let persist_change = infer_persistence_change(kind, job.command, &job.payload);

        let context = JobContext {
            request_id: job.request_id,
            command_line: job.command_line.clone(),
            task_id: job.task_id.clone(),
            created_at: job.created_at.clone(),
            operator: job.operator.clone(),
            persist_change,
        };
        let request_key = (agent_id, job.request_id);
        let mut jobs = entry.jobs.lock().await;
        if jobs.len() >= MAX_JOB_QUEUE_DEPTH {
            return Err(TeamserverError::QueueFull {
                agent_id,
                max_queue_depth: MAX_JOB_QUEUE_DEPTH,
                queued: jobs.len(),
            });
        }
        jobs.push_back(job);

        {
            let mut contexts = self.request_contexts.write().await;
            contexts.insert(request_key, context);
            if contexts.len() > MAX_REQUEST_CONTEXTS {
                evict_oldest_contexts(&mut contexts, MAX_REQUEST_CONTEXTS / 2);
            }
        }

        Ok(())
    }

    /// Pop the next queued job for an agent, if one exists.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn dequeue_job(&self, agent_id: u32) -> Result<Option<Job>, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let mut jobs = entry.jobs.lock().await;
        Ok(jobs.pop_front())
    }

    /// Drain all queued jobs for an agent in FIFO order.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn dequeue_jobs(&self, agent_id: u32) -> Result<Vec<Job>, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let mut jobs = entry.jobs.lock().await;
        Ok(jobs.drain(..).collect())
    }

    /// 最多取出 `limit` 个排队任务（FIFO）。
    ///
    /// 与 `dequeue_jobs` 的区别：大文件上传会把队列堆到上千个分块，
    /// 全量 drain 后一次性加密/序列化会让 teamserver 内存翻倍。
    /// 限量取出让单次响应有上界，剩余任务留到下一次轮询继续派发。
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id), limit))]
    pub async fn dequeue_jobs_limited(
        &self,
        agent_id: u32,
        limit: usize,
    ) -> Result<Vec<Job>, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let mut jobs = entry.jobs.lock().await;
        // `usize::min` 避免 limit 大于队列长度时越界；0 表示本次不派发。
        let take = limit.min(jobs.len());
        Ok(jobs.drain(..take).collect())
    }

    /// 返回当前排队任务数量（不做克隆，供大文件上传的水位控制使用）。
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn queued_job_count(&self, agent_id: u32) -> usize {
        let Some(entry) = self.entry(agent_id).await else { return 0 };
        let jobs = entry.jobs.lock().await;
        jobs.len()
    }

    /// 取消指定 agent 队列中属于 `task_id` 的全部未派发任务（用于中途取消大文件上传）。
    ///
    /// 返回实际移除的队列任务条数。
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id), task_id))]
    pub async fn cancel_jobs_by_task_id(
        &self,
        agent_id: u32,
        task_id: &str,
    ) -> Result<usize, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let mut jobs = entry.jobs.lock().await;
        let before = jobs.len();
        jobs.retain(|job| job.task_id != task_id);
        Ok(before.saturating_sub(jobs.len()))
    }

    /// 统计指定 `task_id` 尚在队列中等待派发的 `CommandMemFile` 分块总字节数。
    ///
    /// `CommandMemFile` 载荷头布局：`[mem_file_id: u32 LE][total_size: u64 LE][chunk_len: u32 LE][data...]`。
    pub async fn remaining_memfile_bytes_for_task(&self, agent_id: u32, task_id: &str) -> u64 {
        const MEMFILE_HEADER_LEN: usize = 16;
        let Some(entry) = self.entry(agent_id).await else { return 0 };
        let memfile_cmd = u32::from(red_cell_common::demon::DemonCommand::CommandMemFile);
        let jobs = entry.jobs.lock().await;
        jobs.iter()
            .filter(|job| {
                job.task_id == task_id
                    && job.command == memfile_cmd
                    && job.payload.len() >= MEMFILE_HEADER_LEN
            })
            .map(|job| {
                let len = u32::from_le_bytes([
                    job.payload[12],
                    job.payload[13],
                    job.payload[14],
                    job.payload[15],
                ]);
                u64::from(len)
            })
            .sum()
    }

    /// Return a snapshot of the current queued jobs for an agent.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn queued_jobs(&self, agent_id: u32) -> Result<Vec<Job>, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let jobs = entry.jobs.lock().await;
        Ok(jobs.iter().cloned().collect())
    }

    /// Return a stable snapshot of every queued job across all tracked agents.
    #[instrument(skip(self))]
    pub async fn queued_jobs_all(&self) -> Vec<QueuedJob> {
        let entries = {
            let entries = self.entries.read().await;
            entries
                .iter()
                .map(|(agent_id, entry)| (*agent_id, Arc::clone(entry)))
                .collect::<Vec<_>>()
        };

        let mut queued = Vec::new();
        for (agent_id, entry) in entries {
            let jobs = entry.jobs.lock().await;
            queued.extend(jobs.iter().cloned().map(|job| QueuedJob { agent_id, job }));
        }

        queued.sort_by_key(|queued_job| (queued_job.agent_id, queued_job.job.request_id));
        queued
    }

    /// Return the retained task metadata for a callback request, if known.
    ///
    /// Contexts are not consumed on read because multi-phase callbacks
    /// (e.g. file downloads, output + error pairs) may reference the same
    /// `(agent_id, request_id)` more than once.  Bounded eviction in
    /// [`Self::enqueue_job`] and cleanup in [`Self::mark_dead`] /
    /// [`Self::remove`] prevent unbounded growth.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id), request_id))]
    pub async fn request_context(&self, agent_id: u32, request_id: u32) -> Option<JobContext> {
        self.request_contexts.read().await.get(&(agent_id, request_id)).cloned()
    }

    /// Return the queued job and its FIFO index when `task_id` matches the
    /// stable task label.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn queued_job_lookup_by_task_id(
        &self,
        agent_id: u32,
        task_id: &str,
    ) -> Result<Option<(usize, Job)>, TeamserverError> {
        let jobs = self.queued_jobs(agent_id).await?;
        for (idx, job) in jobs.iter().enumerate() {
            if job.task_id == task_id {
                return Ok(Some((idx, job.clone())));
            }
        }
        Ok(None)
    }

    /// Find retained request metadata by stable `task_id` (scan of bounded context map).
    pub async fn request_context_lookup_by_task_id(
        &self,
        agent_id: u32,
        task_id: &str,
    ) -> Option<(u32, JobContext)> {
        let contexts = self.request_contexts.read().await;
        for (&(aid, rid), ctx) in contexts.iter() {
            if aid == agent_id && ctx.task_id == task_id {
                return Some((rid, ctx.clone()));
            }
        }
        None
    }

    pub(super) async fn purge_request_contexts(&self, agent_id: u32) {
        self.request_contexts.write().await.retain(|&(aid, _), _| aid != agent_id);
    }

    /// Return the number of retained request contexts (test-only).
    #[cfg(test)]
    pub(super) async fn request_contexts_count(&self) -> usize {
        self.request_contexts.read().await.len()
    }
}

/// Evict the oldest entries (by `created_at` timestamp) until the map has
/// at most `target_size` entries.  The `created_at` field is an RFC 3339
/// timestamp string and sorts lexicographically.
pub(super) fn evict_oldest_contexts(
    contexts: &mut HashMap<(u32, u32), JobContext>,
    target_size: usize,
) {
    if contexts.len() <= target_size {
        return;
    }
    let to_remove = contexts.len() - target_size;
    let mut entries: Vec<_> = contexts.iter().map(|(k, v)| (*k, v.created_at.clone())).collect();
    entries.sort_unstable_by(|a, b| a.1.cmp(&b.1));
    for (key, _) in entries.into_iter().take(to_remove) {
        contexts.remove(&key);
    }
}
