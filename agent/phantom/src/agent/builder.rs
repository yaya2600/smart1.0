//! `PhantomAgent` construction and session-crypto bootstrap.

use crate::command::PhantomState;
use crate::config::PhantomConfig;
use crate::error::PhantomError;
use crate::transport::HttpTransport;

use super::PhantomAgent;

impl PhantomAgent {
    /// Create a new agent with a random non-zero id and pending ECDH session.
    pub fn new(config: PhantomConfig) -> Result<Self, PhantomError> {
        config.validate()?;

        let agent_id = rand::random::<u32>() | 1;
        let transport = HttpTransport::new(&config)?;

        Ok(Self {
            agent_id,
            config,
            transport,
            callback_seq: 1,
            state: PhantomState::default(),
            ecdh_session: None,
            last_task_at: None,
        })
    }
}
