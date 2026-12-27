//! Lifecycle operations on the agent registry: initial registration,
//! re-registration (session restart), and removal.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use red_cell_common::AgentRecord;
use tracing::instrument;

use crate::database::{DeferredWrite, TeamserverError};

use super::{AgentEntry, AgentEntryState, AgentRegistry};

impl AgentRegistry {
    /// Insert a newly registered agent and persist it to SQLite.
    #[instrument(skip(self, agent), fields(agent_id = format_args!("0x{:08X}", agent.agent_id)))]
    pub async fn insert(&self, agent: AgentRecord) -> Result<(), TeamserverError> {
        self.insert_with_listener(agent, "null").await
    }

    /// Insert a newly registered agent and persist its accepting listener.
    #[instrument(skip(self, agent, listener_name), fields(agent_id = format_args!("0x{:08X}", agent.agent_id), listener_name = %listener_name))]
    pub async fn insert_with_listener(
        &self,
        agent: AgentRecord,
        listener_name: &str,
    ) -> Result<(), TeamserverError> {
        self.insert_full(agent, listener_name, false, false).await
    }

    /// Insert a newly registered agent with explicit control over transport parameters.
    ///
    /// `ecdh_transport` records whether the agent uses ECDH Native Wire v3.
    /// `seq_protected` records whether the agent negotiated callback sequence-number
    /// replay protection (`INIT_EXT_SEQ_PROTECTED`).
    #[instrument(skip(self, agent, listener_name), fields(agent_id = format_args!("0x{:08X}", agent.agent_id), listener_name = %listener_name, ecdh_transport, seq_protected))]
    pub async fn insert_full(
        &self,
        agent: AgentRecord,
        listener_name: &str,
        ecdh_transport: bool,
        seq_protected: bool,
    ) -> Result<(), TeamserverError> {
        let mut entries = self.entries.write().await;

        if entries.contains_key(&agent.agent_id) {
            return Err(TeamserverError::DuplicateAgent { agent_id: agent.agent_id });
        }

        if entries.len() >= self.max_registered_agents {
            return Err(TeamserverError::MaxRegisteredAgentsExceeded {
                max_registered_agents: self.max_registered_agents,
                registered: entries.len(),
            });
        }

        let deferred = DeferredWrite::AgentCreateFull {
            agent: agent.clone(),
            listener_name: listener_name.to_owned(),
            seq_protected,
        };
        let repo = self.repository.clone();
        let ln = listener_name.to_owned();
        self.persist_or_queue(deferred, || {
            let agent_ref = agent.clone();
            let ln = ln.clone();
            async move { repo.create_full(&agent_ref, &ln, seq_protected).await }
        })
        .await?;

        entries.insert(
            agent.agent_id,
            Arc::new(AgentEntry::new(
                agent,
                listener_name.to_owned(),
                AgentEntryState {
                    last_seen_seq: 0,
                    seq_protected,
                    ecdh_transport,
                    replay_attempt_count: 0,
                    lockout_until: None,
                },
            )),
        );
        Ok(())
    }

    /// Update an existing agent's full metadata on re-registration (same `agent_id`, fresh
    /// session).  Resets the last-seen sequence number to 0 and persists all new runtime
    /// fields to SQLite.  Preserves the original `first_call_in` and the operator `note`.
    ///
    /// `seq_protected` records whether the agent negotiated callback sequence-number replay
    /// protection on the fresh session and is persisted atomically with the rest of the
    /// re-registration update so that [`AgentRegistry::is_seq_protected`] and the SQLite row
    /// can never disagree after a re-init.
    #[instrument(skip(self, agent, listener_name), fields(agent_id = format_args!("0x{:08X}", agent.agent_id), listener_name = %listener_name, seq_protected))]
    pub async fn reregister_full(
        &self,
        mut agent: AgentRecord,
        listener_name: &str,
        seq_protected: bool,
    ) -> Result<(), TeamserverError> {
        let entry = self
            .entry(agent.agent_id)
            .await
            .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;

        // Preserve the original first-seen timestamp and the operator's note.
        {
            let old = entry.info.read().await;
            agent.first_call_in = old.first_call_in.clone();
            agent.note = old.note.clone();
        }

        // Persist (or queue if degraded) before updating in-memory state.
        let deferred = DeferredWrite::AgentReregisterFull {
            agent: agent.clone(),
            listener_name: listener_name.to_owned(),
            seq_protected,
        };
        let repo = self.repository.clone();
        let ln = listener_name.to_owned();
        self.persist_or_queue(deferred, || {
            let agent_ref = agent.clone();
            let ln = ln.clone();
            async move { repo.reregister_full(&agent_ref, &ln, seq_protected).await }
        })
        .await?;

        let mut info = entry.info.write().await;
        *info = agent;
        drop(info);

        let mut stored_listener_name = entry.listener_name.write().await;
        *stored_listener_name = listener_name.to_owned();
        drop(stored_listener_name);

        // Reset transport state — the re-registering agent starts a fresh session.
        entry.ecdh_transport.store(true, Ordering::Relaxed);
        entry.seq_protected.store(seq_protected, Ordering::Relaxed);
        // Reset last_seen_seq to 0 so the fresh session begins at seq=1.
        *entry.last_seen_seq.lock().await = 0;
        // Clear any replay lockout — a fresh registration proves the agent is legitimate.
        *entry.replay_attempt_count.lock().await = 0;
        *entry.lockout_until.lock().await = None;
        entry.packet_ring.lock().await.clear();

        Ok(())
    }

    /// Remove an agent from memory and SQLite.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn remove(&self, agent_id: u32) -> Result<AgentRecord, TeamserverError> {
        self.clear_links_for_agent(agent_id).await?;
        self.purge_request_contexts(agent_id).await;
        let entry = {
            let mut entries = self.entries.write().await;
            entries.remove(&agent_id).ok_or(TeamserverError::AgentNotFound { agent_id })?
        };

        self.repository.delete(agent_id).await?;
        self.run_cleanup_hooks(agent_id).await;

        let info = entry.info.read().await;
        Ok(info.clone())
    }
}
