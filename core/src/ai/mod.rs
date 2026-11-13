//! SmartLink 单进程内置 AI 运行时。
//!
//! 本模块从原 teamserver 的 `ai` 子树迁入，只保留单用户、无 HTTP 依赖的业务层：
//! provider 客户端、run 状态机、停止原因与工具结果类型。工具执行层后续按
//! `CoreCommand` 直调核心，不再过任何内部 REST/WebSocket 通道。

pub mod provider;
pub mod state_machine;
pub mod stop_reason;
pub mod types;

pub use provider::{ProviderClient, ProviderConfig, ProviderError, ProviderKind};
pub use state_machine::{RunStatus, TransitionError, transition};
pub use stop_reason::StopReason;
pub use types::{ToolContent, ToolDefinition, ToolError, ToolOutcome, content_to_json};
