//! Havoc-compatible teamserver profile parsing.

mod escape;
mod serde_helpers;

mod ai;
mod api;
mod demon;
mod listeners;
mod profile;
mod teamserver;

#[cfg(test)]
mod tests;

pub use ai::{AiConfig, AiProviderConfig, McpServerConfig, McpServerKind};
pub use api::{ApiConfig, ApiKeyConfig, DiscordWebHookConfig, ServiceConfig, WebHookConfig};
pub use demon::{
    BinaryConfig, DemonConfig, HeaderConfig, JobExecutionMode, ProcessInjectionConfig,
    VersionedInitSecret,
};
pub use escape::escape_hcl_string;
pub use listeners::{
    DnsListenerConfig, ExternalListenerConfig, HclHttpListenerProxyConfig,
    HclHttpListenerResponseConfig, HttpListenerCertConfig, ListenersConfig,
    ProfileHttpListenerConfig, SmbListenerConfig,
};
pub use profile::{Profile, ProfileError, ProfileValidationError};
pub use teamserver::{
    BuildConfig, DatabaseConfig, LogFileConfig, LogFormat, LogRotation, LoggingConfig,
    ObservabilityConfig, OperatorConfig, OperatorRole, OperatorsConfig, TeamserverConfig,
};
