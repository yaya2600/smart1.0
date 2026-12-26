//! SmartLink 单进程内置 AI 运行时。
//!
//! 本模块从原 teamserver 的 `ai` 子树迁入，只保留单用户、无 HTTP 依赖的业务层：
//! provider 客户端、run 状态机、会话与 run 持久化、停止原因与工具结果类型。
//! 工具执行层后续按 `CoreCommand` 直调核心，不再过任何内部 REST/WebSocket 通道。

// 测试允许 unwrap 断言；生产代码仍由 workspace lint 禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod agent_loop;
pub mod chat_store;
pub mod context_bridge;
pub mod knowledge;
pub mod mcp;
pub mod memory;
/// 感知阶梯：把一帧画面按五档压缩成模型可读产物（纯逻辑，不碰网络/DB/Tauri）。
pub mod perception;
pub mod provider;
pub mod redact;
pub mod results;
pub mod risk;
pub mod run;
pub mod run_store;
pub mod skill;
pub mod state_machine;
pub mod stop_reason;
pub mod time;
pub mod tools;
pub mod types;

pub use chat_store::{
    ChatSessionStore, MAX_PERSISTED_SESSIONS, MAX_SESSION_BYTES, MAX_SESSION_MESSAGES,
};
pub use knowledge::{
    DistillResult, KnowledgeEntry, KnowledgeKind, KnowledgeStore, MAX_INJECTED_KNOWLEDGE,
    NewKnowledge,
};
pub use mcp::{McpHub, McpServerConfig, McpServerStatus, McpServerView};
pub use memory::{
    MemoryEntry, MemoryKind, MemoryScope, MemorySource, MemoryStore, MemoryTrust,
    MemoryWriteOutcome, MergeHint, NewMemory,
};
pub use provider::{ProviderClient, ProviderConfig, ProviderError, ProviderKind};
pub use risk::{RiskAssessment, assess};
pub use run_store::{RunEventRecord, RunRecord, RunStore};
pub use skill::{
    InvalidSkill, MAX_INJECTED_SKILLS, SkillError, SkillListing, SkillMeta, SkillRegistry,
    SkillRisk, SkillSummary, SkillWriteOutcome,
};
pub use state_machine::{RunStatus, TransitionError, transition};
pub use stop_reason::StopReason;
pub use types::{ToolContent, ToolDefinition, ToolError, ToolOutcome, content_to_json};
