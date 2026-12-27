//! Agent transport queries.

use std::sync::atomic::Ordering;

use tracing::instrument;

use super::AgentRegistry;

impl AgentRegistry {
    /// Query whether an agent uses ECDH transport.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    #[must_use]
    pub async fn is_ecdh_transport(&self, agent_id: u32) -> bool {
        self.entry(agent_id)
            .await
            .map(|e| e.ecdh_transport.load(Ordering::Relaxed))
            .unwrap_or(false)
    }
}
