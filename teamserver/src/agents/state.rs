//! State-mutation operations on the agent registry: updating agent metadata,
//! marking agents dead, setting operator notes, refreshing call-in timestamps,
//! and registering cleanup hooks.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use red_cell_common::AgentRecord;
use tracing::{instrument, warn};

use super::AgentRegistry;
use crate::database::{DatabaseHealthState, DeferredWrite, TeamserverError, WriteQueue};

/// 单个入站传输租约的最长有效期。
///
/// 半开连接（对端掉线但不发 FIN/RST）会让读取协程永久停在 `body.frame()`，
/// 租约无法释放，活性巡检就一直跳过该代理，表现为永远 Active。超过本时限的
/// 租约按泄漏处理：巡检不再视其为“传输中”，并从记录中剔除；泄漏的
/// [`TransferLease`] 之后 drop 也只是空操作。
///
/// 必须大于 HTTP 请求体的整包读取上限（30 分钟），否则正常的大包读取到一半
/// 就失去租约保护，巡检可能清掉仍在使用的 ECDH 会话。
pub(crate) const TRANSFER_LEASE_MAX_AGE: Duration = Duration::from_secs(45 * 60);

/// 代理 ID → 该代理所有未释放租约的开始时刻。
///
/// 每个元素对应一次未释放的 [`TransferLease`]。用时刻列表而不是单纯计数，
/// 是为了能精确剔除“挂起过久”的那一个，同时保留同一代理上仍然健康的并发租约。
pub(crate) type TransferLeaseTable = HashMap<u32, Vec<Instant>>;

/// 入站大包传输租约。
///
/// HTTP 监听器识别出已知 ECDH 会话后获取，持有到本轮请求处理结束。租约存续
/// 期间活性巡检不会把该代理判定为超时，避免正在上传的 14 MB 级截图或文件包
/// 因会话行被清理而在分类阶段解密失败。
pub struct TransferLease {
    /// 租约所属代理 ID。
    agent_id: u32,
    /// 本次租约的开始时刻；drop 时按值精确移除，避免误删同一代理的并发租约。
    started_at: Instant,
    /// 共享的租约表；drop 时移除本租约对应的时刻。
    leases: Arc<StdMutex<TransferLeaseTable>>,
}

impl Drop for TransferLease {
    fn drop(&mut self) {
        let mut leases = match self.leases.lock() {
            Ok(guard) => guard,
            // 锁中毒只可能来自其它线程 panic；租约表结构仍然有效，继续使用。
            Err(poisoned) => poisoned.into_inner(),
        };
        let now_empty = match leases.get_mut(&self.agent_id) {
            Some(starts) => {
                // 找到本租约的开始时刻并移除；理论上必然存在，缺失时保持原样。
                if let Some(position) =
                    starts.iter().position(|started| *started == self.started_at)
                {
                    starts.remove(position);
                }
                starts.is_empty()
            }
            None => false,
        };
        if now_empty {
            leases.remove(&self.agent_id);
        }
    }
}

/// 心跳审计的最小写入间隔。
///
/// 单位：秒。Demon 默认 `sleep_delay = 1`，即每个代理每秒发一次
/// `DEMON_COMMAND_GET_JOB`；若每次轮询都写一条 `agent.checkin` 审计，
/// 单代理每天将新增约 8.6 万行，审计检索会失去意义。取 60 秒后，审计里
/// 仍能看到“该代理最近一分钟内仍在活动”，同时把心跳噪声压到每分钟最多一行。
pub(crate) const HEARTBEAT_AUDIT_INTERVAL: Duration = Duration::from_secs(60);

impl AgentRegistry {
    /// 判断本次心跳是否应当写入审计行，并在判定为“应当写”时记录当前时刻。
    ///
    /// 返回 `true` 表示距该代理上次心跳审计已超过
    /// [`HEARTBEAT_AUDIT_INTERVAL`]，调用方应补写一条 `agent.checkin`；
    /// 返回 `false` 表示仍在节流窗口内，只需刷新 `last_call_in`。
    ///
    /// 判定与记录在同一把锁内完成，避免同一代理的并发心跳同时判定为
    /// “应当写”而落出重复审计行。
    pub(crate) fn claim_heartbeat_audit(&self, agent_id: u32, now: Instant) -> bool {
        let mut table = match self.heartbeat_audit_at.lock() {
            Ok(guard) => guard,
            // 锁中毒只可能来自其它线程 panic；表结构本身仍可继续使用。
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(last) = table.get(&agent_id)
            && now.saturating_duration_since(*last) < HEARTBEAT_AUDIT_INTERVAL
        {
            return false;
        }
        table.insert(agent_id, now);
        true
    }

    /// 丢弃某个代理的心跳审计节流记录。
    ///
    /// 代理注册（含重新注册）和移除时调用：新会话的第一条心跳应立即产生审计，
    /// 不应受上一会话遗留的 60 秒窗口压制；移除后也不再需要保留该键。
    pub(crate) fn forget_heartbeat_audit(&self, agent_id: u32) {
        let mut table = match self.heartbeat_audit_at.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        table.remove(&agent_id);
    }
    /// 标记一次入站大包传输开始，返回的租约在 drop 时自动结束。
    #[must_use]
    pub fn begin_transfer(&self, agent_id: u32) -> TransferLease {
        self.record_transfer_start(agent_id, Instant::now())
    }

    /// 以指定开始时刻登记租约；仅测试使用，用来模拟“已经挂起很久”的请求。
    #[cfg(test)]
    #[must_use]
    pub(crate) fn begin_transfer_at(&self, agent_id: u32, started_at: Instant) -> TransferLease {
        self.record_transfer_start(agent_id, started_at)
    }

    /// 登记一条租约记录并返回持有它的句柄。
    fn record_transfer_start(&self, agent_id: u32, started_at: Instant) -> TransferLease {
        let mut leases = match self.transfer_leases.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        leases.entry(agent_id).or_default().push(started_at);
        TransferLease { agent_id, started_at, leases: Arc::clone(&self.transfer_leases) }
    }

    /// 该代理是否有正在进行的入站大包传输。
    ///
    /// 先剔除超过 [`TRANSFER_LEASE_MAX_AGE`] 仍未释放的记录，避免半开连接把
    /// 代理永久钉在 Active 状态；剔除后仍有记录才算真正在传输。
    #[must_use]
    pub fn has_active_transfer(&self, agent_id: u32) -> bool {
        let mut leases = match self.transfer_leases.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let now = Instant::now();
        let (pruned, active) = match leases.get_mut(&agent_id) {
            Some(starts) => {
                let before = starts.len();
                starts.retain(|started| {
                    now.saturating_duration_since(*started) < TRANSFER_LEASE_MAX_AGE
                });
                (before - starts.len(), !starts.is_empty())
            }
            None => (0, false),
        };
        if pruned > 0 {
            warn!(
                agent_id = format_args!("0x{agent_id:08X}"),
                pruned,
                max_age_secs = TRANSFER_LEASE_MAX_AGE.as_secs(),
                "dropped stale inbound transfer lease(s); the request likely hung on a half-open connection"
            );
        }
        if !active {
            leases.remove(&agent_id);
        }
        active
    }

    /// Attach database health state and write queue for degraded-mode support.
    ///
    /// When the health state indicates degradation, write operations update
    /// in-memory state optimistically and queue the database write for later
    /// replay via the [`WriteQueue`].
    pub fn set_degraded_mode_support(
        &mut self,
        health_state: DatabaseHealthState,
        write_queue: WriteQueue,
    ) {
        self.health_state = Some(health_state);
        self.write_queue = Some(write_queue);
    }

    /// Replace the stored metadata for an existing agent and persist the change.
    #[instrument(skip(self, agent), fields(agent_id = format_args!("0x{:08X}", agent.agent_id)))]
    pub async fn update_agent(&self, agent: AgentRecord) -> Result<(), TeamserverError> {
        let listener_name =
            self.listener_name(agent.agent_id).await.unwrap_or_else(|| "null".to_owned());
        self.update_agent_with_listener(agent, &listener_name).await
    }

    /// Replace the stored metadata and listener provenance for an existing agent.
    #[instrument(skip(self, agent, listener_name), fields(agent_id = format_args!("0x{:08X}", agent.agent_id), listener_name = %listener_name))]
    pub async fn update_agent_with_listener(
        &self,
        agent: AgentRecord,
        listener_name: &str,
    ) -> Result<(), TeamserverError> {
        let entry = self
            .entry(agent.agent_id)
            .await
            .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;

        let deferred = DeferredWrite::AgentUpdate {
            agent: agent.clone(),
            listener_name: listener_name.to_owned(),
        };
        let repo = self.repository.clone();
        let ln = listener_name.to_owned();
        self.persist_or_queue(deferred, || {
            let agent_ref = agent.clone();
            let ln = ln.clone();
            async move { repo.update_with_listener(&agent_ref, &ln).await }
        })
        .await?;

        let mut info = entry.info.write().await;
        *info = agent;
        drop(info);
        let mut stored_listener_name = entry.listener_name.write().await;
        *stored_listener_name = listener_name.to_owned();
        Ok(())
    }

    /// Mark an agent inactive with the supplied reason and persist the status change.
    #[instrument(skip(self, reason), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn mark_dead(
        &self,
        agent_id: u32,
        reason: impl Into<String>,
    ) -> Result<(), TeamserverError> {
        let reason = reason.into();
        self.mark_subtree_member_dead(agent_id, &reason).await?;

        let descendants = self.child_subtree(agent_id).await;
        for child_id in descendants {
            self.mark_subtree_member_dead(child_id, "pivot parent disconnected").await?;
            self.clear_links_for_agent(child_id).await?;
            self.purge_request_contexts(child_id).await;
        }

        self.clear_links_for_agent(agent_id).await?;
        self.purge_request_contexts(agent_id).await;
        self.refresh_active_agent_gauge().await;
        Ok(())
    }

    /// Update an operator-authored note for an agent and persist the change.
    #[instrument(skip(self, note), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn set_note(
        &self,
        agent_id: u32,
        note: impl Into<String>,
    ) -> Result<AgentRecord, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let note = note.into();

        self.repository.set_note(agent_id, &note).await?;

        let mut info = entry.info.write().await;
        info.note = note;
        Ok(info.clone())
    }

    /// Register an async cleanup hook that runs whenever an agent is marked dead or removed.
    pub fn register_cleanup_hook<F, Fut>(&self, hook: F)
    where
        F: Fn(u32) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut cleanup_hooks = match self.cleanup_hooks.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("agent cleanup hooks mutex poisoned — recovering");
                poisoned.into_inner()
            }
        };
        cleanup_hooks.push(Arc::new(move |agent_id| Box::pin(hook(agent_id))));
    }

    /// Update an agent's last callback timestamp and persist the change.
    #[instrument(skip(self, last_call_in), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn set_last_call_in(
        &self,
        agent_id: u32,
        last_call_in: impl Into<String>,
    ) -> Result<AgentRecord, TeamserverError> {
        let entry =
            self.entry(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
        let last_call_in = last_call_in.into();

        // Snapshot the fields we are about to mutate so we can roll back on
        // persistence failure and keep in-memory state consistent with SQLite.
        let (prev_last_call_in, prev_active, prev_reason) = {
            let info = entry.info.read().await;
            (info.last_call_in.clone(), info.active, info.reason.clone())
        };

        let updated = {
            let mut info = entry.info.write().await;
            info.last_call_in = last_call_in;
            if !info.active {
                info.active = true;
                info.reason.clear();
            }
            info.clone()
        };

        let listener_name = entry.listener_name.read().await.clone();
        if let Err(err) = self.repository.update_with_listener(&updated, &listener_name).await {
            // Roll back the in-memory mutation so callers never observe a
            // state that diverges from what is persisted.
            let mut info = entry.info.write().await;
            info.last_call_in = prev_last_call_in;
            info.active = prev_active;
            info.reason = prev_reason;
            return Err(err);
        }
        Ok(updated)
    }
}
