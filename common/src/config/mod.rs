//! 运行配置结构。
//!
//! v2 不再读取 `.yaotl` 文件：`Profile` 只是内存里的默认值集合，真实配置由
//! 数据库表 `ts_settings` / `ts_listeners` 提供。HCL 解析仅保留给测试夹具。

#[cfg(any(test, feature = "test-utils"))]
mod escape;
mod serde_helpers;

mod ai;
mod ai_budget;
mod demon;
mod listeners;
mod profile;
mod teamserver;

#[cfg(test)]
mod tests;

pub use ai::{AiConfig, AiProviderConfig};
pub use ai_budget::AiBudgetConfig;
pub use demon::{
    BinaryConfig, DemonConfig, HeaderConfig, JobExecutionMode, ProcessInjectionConfig,
    VersionedInitSecret,
};
#[cfg(any(test, feature = "test-utils"))]
pub use escape::escape_hcl_string;
pub use listeners::{
    HclHttpListenerProxyConfig, HclHttpListenerResponseConfig, HttpListenerCertConfig,
    ListenersConfig, ProfileHttpListenerConfig,
};
pub use profile::{Profile, ProfileValidationError};
pub use teamserver::{
    BuildConfig, DatabaseConfig, LogFileConfig, LogFormat, LogRotation, LoggingConfig,
    ObservabilityConfig, OperatorRole, TeamserverConfig,
};
