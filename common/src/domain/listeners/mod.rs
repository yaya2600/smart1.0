//! Listener protocol, configuration, and kill-date types.

mod config;
mod kill_date;
mod protocol;

pub use config::{
    HttpListenerConfig, HttpListenerProxyConfig, HttpListenerResponseConfig, ListenerTlsConfig,
};
pub use kill_date::{parse_kill_date_to_epoch, validate_kill_date};
pub use protocol::ListenerProtocol;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Shared listener configuration enum.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "protocol", content = "config", rename_all = "snake_case")]
pub enum ListenerConfig {
    /// HTTP or HTTPS listener settings.
    Http(Box<HttpListenerConfig>),
}

impl ListenerConfig {
    /// Return the listener display name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Http(config) => &config.name,
        }
    }

    /// Return the listener protocol family.
    #[must_use]
    pub const fn protocol(&self) -> ListenerProtocol {
        match self {
            Self::Http(_) => ListenerProtocol::Http,
        }
    }
}

impl From<HttpListenerConfig> for ListenerConfig {
    fn from(config: HttpListenerConfig) -> Self {
        Self::Http(Box::new(config))
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
