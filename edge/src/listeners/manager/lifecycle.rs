//! Listener start/stop lifecycle and per-protocol runtime spawning.
//!
//! Implements the `start`, `stop`, and internal `*_locked` variants on
//! [`super::ListenerManager`], plus the free function
//! [`spawn_managed_listener_task`] that wraps a listener future in a Tokio
//! task and persists the terminal state when it exits.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use red_cell_common::ListenerConfig;
use red_cell_common::operator::{
    EventCode, Message, MessageHead, OperatorMessage, TeamserverLogInfo,
};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use tracing::{info, instrument, warn};

use super::ListenerManager;
use super::ListenerManagerError;
use super::ListenerRuntimeFuture;
use smartlink_core::ListenerRepository;
use smartlink_core::agent_events::agent_mark_event;
use smartlink_core::database::ListenerStatus;

/// 停止监听器时等待运行时任务自行退出的上限。
///
/// 正常情况下 `Handle::shutdown()` 会让 accept 循环立刻返回，任务在毫秒级退出；
/// 5 秒是给异常任务留的兜底窗口，超过后直接 abort，避免 stop 接口被卡死。
const LISTENER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// 等待运行时任务退出期间轮询 `JoinHandle::is_finished()` 的间隔。
const LISTENER_STOP_POLL: Duration = Duration::from_millis(20);

impl ListenerManager {
    /// Start the named listener runtime.
    #[instrument(skip(self), fields(listener_name = %name))]
    pub async fn start(&self, name: &str) -> Result<super::ListenerSummary, ListenerManagerError> {
        let _guard = self.operations.lock().await;
        self.start_locked(name).await
    }

    /// Stop the named listener runtime.
    #[instrument(skip(self), fields(listener_name = %name))]
    pub async fn stop(&self, name: &str) -> Result<super::ListenerSummary, ListenerManagerError> {
        let _guard = self.operations.lock().await;
        self.stop_locked(name).await
    }

    pub(super) async fn start_locked(
        &self,
        name: &str,
    ) -> Result<super::ListenerSummary, ListenerManagerError> {
        let repository = self.repository();
        let listener = repository
            .get(name)
            .await?
            .ok_or_else(|| ListenerManagerError::ListenerNotFound { name: name.to_owned() })?;
        self.prune_finished_handle(name).await;
        if self.active_handles.read().await.contains_key(name) {
            return Err(ListenerManagerError::ListenerAlreadyRunning { name: name.to_owned() });
        }

        match self.spawn_listener_runtime(&listener.config).await {
            Ok(handle) => {
                self.active_handles.write().await.insert(name.to_owned(), handle);
                repository.set_state(name, ListenerStatus::Running, None).await?;
                info!(listener = name, protocol = %listener.protocol, "listener started");
                for warning in super::super::opsec::opsec_warnings(&listener.config) {
                    warn!(listener = name, "{warning}");
                    self.events.broadcast(OperatorMessage::TeamserverLog(Message {
                        head: MessageHead {
                            event: EventCode::Teamserver,
                            user: String::new(),
                            timestamp: String::new(),
                            one_time: String::new(),
                        },
                        info: TeamserverLogInfo { text: warning.to_owned() },
                    }));
                }
                self.summary(name).await
            }
            Err(error) => {
                let error_text = error.to_string();
                repository
                    .set_state(name, ListenerStatus::Error, Some(error_text.as_str()))
                    .await?;
                warn!(listener = name, error = %error_text, "listener failed to start");
                Err(ListenerManagerError::StartFailed {
                    name: name.to_owned(),
                    message: error_text,
                })
            }
        }
    }

    pub(super) async fn stop_locked(
        &self,
        name: &str,
    ) -> Result<super::ListenerSummary, ListenerManagerError> {
        let repository = self.repository();

        if repository.get(name).await?.is_none() {
            return Err(ListenerManagerError::ListenerNotFound { name: name.to_owned() });
        }

        let Some(handle) = self.active_handles.write().await.remove(name) else {
            // 运行时已自行退出时任务会从 active_handles 摘掉自己，但控制句柄可能还在表里，
            // 这里一并清掉，避免下一次同名启动读到过期句柄。
            self.server_handles.write().await.remove(name);
            return Err(ListenerManagerError::ListenerNotRunning { name: name.to_owned() });
        };

        // 先关传输面：释放监听端口并让所有已建立连接真正断开。
        self.shutdown_runtime(name, handle).await;

        // 传输面已关，归属该监听器的会话不可能再回连，主动置离线并广播状态。
        self.mark_listener_agents_dead(name).await;

        // Stop the cert file-watcher task if one was spawned for this listener.
        if let Some(watcher) = self.watcher_handles.write().await.remove(name) {
            watcher.abort();
            let _ = watcher.await;
        }

        // Remove the live TLS config handle so hot-reload calls are rejected after stop.
        self.tls_configs.write().await.remove(name);

        repository.set_state(name, ListenerStatus::Stopped, None).await?;
        info!(listener = name, "listener stopped");
        self.summary(name).await
    }

    /// 关停一个已经从 `active_handles` 取出的监听器运行时任务。
    ///
    /// 必须先通知 axum-server 的控制句柄再等任务退出：`JoinHandle::abort()` 只作用于
    /// 外层 accept 循环，axum-server 内部为每条连接单独 spawn 的任务不在该 JoinHandle
    /// 的取消范围内，直接 abort 会留下仍持有 socket 的孤儿连接（端口显示 ESTABLISHED）。
    pub(super) async fn shutdown_runtime(&self, name: &str, handle: JoinHandle<()>) {
        let connection_count = match self.server_handles.write().await.remove(name) {
            Some(server_handle) => {
                let count = server_handle.connection_count();
                server_handle.shutdown();
                count
            }
            None => 0,
        };
        info!(listener = name, connection_count, "listener transport shutdown signalled");

        let handle = handle;
        let deadline = tokio::time::Instant::now() + LISTENER_STOP_TIMEOUT;
        while !handle.is_finished() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(LISTENER_STOP_POLL).await;
        }
        if !handle.is_finished() {
            warn!(listener = name, "listener runtime still running after shutdown; aborting");
            handle.abort();
        }
        if let Err(error) = handle.await
            && error.is_panic()
        {
            warn!(listener = name, "listener task panicked during stop: {error}");
        }
    }

    /// 把归属 `listener_name` 的所有在线会话标记为离线。
    ///
    /// 监听器停止后这些 agent 的唯一下行通道已经消失，继续显示在线会让界面与真实状态
    /// 长期不一致（要等 liveness 超时才纠正），因此这里立即摘除并广播会话状态事件。
    async fn mark_listener_agents_dead(&self, listener_name: &str) {
        let agent_ids: Vec<u32> = self
            .agent_registry
            .list_with_listeners()
            .await
            .into_iter()
            .filter(|(agent, listener)| agent.active && listener == listener_name)
            .map(|(agent, _)| agent.agent_id)
            .collect();

        if agent_ids.is_empty() {
            return;
        }

        let reason = format!("listener `{listener_name}` stopped");
        let mut marked = 0usize;
        for agent_id in agent_ids {
            match self.agent_registry.mark_dead(agent_id, reason.clone()).await {
                Ok(()) => {
                    marked += 1;
                    if let Some(agent) = self.agent_registry.get(agent_id).await {
                        self.events.broadcast(agent_mark_event(&agent));
                    }
                }
                Err(error) => warn!(
                    listener = listener_name,
                    agent_id = format_args!("0x{agent_id:08X}"),
                    %error,
                    "failed to mark agent offline after listener stop"
                ),
            }
        }

        info!(listener = listener_name, marked, "listener agents marked offline");
    }

    async fn prune_finished_handle(&self, name: &str) {
        let should_remove = {
            let handles = self.active_handles.read().await;
            handles.get(name).is_some_and(JoinHandle::is_finished)
        };

        if should_remove {
            self.active_handles.write().await.remove(name);
            self.server_handles.write().await.remove(name);
        }
    }

    async fn spawn_listener_runtime(
        &self,
        config: &ListenerConfig,
    ) -> Result<JoinHandle<()>, ListenerManagerError> {
        let runtime = match config {
            ListenerConfig::Http(config) => {
                super::super::http::spawn_http_listener_runtime(
                    config,
                    self.agent_registry.clone(),
                    self.events.clone(),
                    self.database.clone(),
                    self.sockets.clone(),
                    self.downloads.clone(),
                    self.shutdown.clone(),
                    self.max_pivot_chain_depth,
                    self.init_secret_config(),
                    self.demon_allow_legacy_ctr,
                    self.tls_configs.clone(),
                    self.watcher_handles.clone(),
                )
                .await
            }
        }?;

        // 句柄必须在任务启动前登记：stop 与运行时异常退出都可能并发访问这张表。
        self.server_handles.write().await.insert(config.name().to_owned(), runtime.server_handle);

        Ok(spawn_managed_listener_task(
            config.name().to_owned(),
            runtime.runtime,
            self.repository(),
            self.active_handles.clone(),
        ))
    }
}

/// Wrap a listener runtime future in a Tokio task and persist the terminal
/// state when it exits.
pub(crate) fn spawn_managed_listener_task(
    name: String,
    runtime: ListenerRuntimeFuture,
    repository: ListenerRepository,
    active_handles: Arc<RwLock<BTreeMap<String, JoinHandle<()>>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let outcome = runtime.await;
        active_handles.write().await.remove(&name);

        match outcome {
            Ok(()) => {
                if let Err(error) = repository.set_state(&name, ListenerStatus::Stopped, None).await
                {
                    warn!(
                        listener = %name,
                        %error,
                        "listener runtime exited but stopped state could not be persisted"
                    );
                } else {
                    info!(listener = %name, "listener runtime exited");
                }
            }
            Err(message) => {
                if let Err(error) =
                    repository.set_state(&name, ListenerStatus::Error, Some(message.as_str())).await
                {
                    warn!(
                        listener = %name,
                        runtime_error = %message,
                        %error,
                        "listener runtime failed and error state could not be persisted"
                    );
                } else {
                    warn!(listener = %name, error = %message, "listener runtime exited with error");
                }
            }
        }
    })
}
