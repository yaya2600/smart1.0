//! Background monitor task: spawns the periodic sweep loop.

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tracing::warn;

use red_cell_common::config::Profile;
use time::OffsetDateTime;

use crate::agents::AgentRegistry;
use crate::events::EventBus;
use crate::sockets::SocketRelayManager;

use super::config::AgentLivenessConfig;
use super::sweep::sweep_dead_agents_at;

/// Handle that owns the background agent liveness monitor task.
#[derive(Debug)]
pub struct AgentLivenessMonitor {
    pub(super) shutdown: Option<oneshot::Sender<()>>,
    pub(super) task: JoinHandle<()>,
}

impl Drop for AgentLivenessMonitor {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.task.abort();
    }
}

impl AgentLivenessMonitor {
    /// 构造一个空转监控，仅供单测装配使用。
    ///
    /// 任务体是永久 pending：不会扫 agent 表，也不会在测试期间产生副作用；
    /// `Drop` 仍会 abort 它，因此不会泄漏到运行时之外。
    #[doc(hidden)]
    #[must_use]
    pub fn idle_for_test() -> Self {
        Self { shutdown: None, task: tokio::spawn(std::future::pending::<()>()) }
    }
}

/// Start a background task that marks stale agents dead and cleans up relay state.
#[must_use]
pub fn spawn_agent_liveness_monitor(
    registry: AgentRegistry,
    sockets: SocketRelayManager,
    events: EventBus,
    profile: &Profile,
) -> AgentLivenessMonitor {
    let config = AgentLivenessConfig::from_profile(profile);
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(config.sweep_interval);
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                _ = ticker.tick() => {
                    if let Err(error) = sweep_dead_agents_at(
                        &registry,
                        &sockets,
                        &events,
                        config,
                        OffsetDateTime::now_utc(),
                    ).await {
                        warn!(%error, "agent liveness sweep failed");
                    }
                }
            }
        }
    });

    AgentLivenessMonitor { shutdown: Some(shutdown_tx), task }
}
