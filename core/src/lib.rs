//! SmartLink 业务核心 crate。
//!
//! 本 crate 从原 teamserver 抽出，不含任何 HTTP/REST/WebSocket 层。
//! 业务逻辑（DB、agent 注册表、listener 管理、payload 构建、AI 运行时）直接被 master Tauri command 调用。
//!
//! 分层约定：本 crate 只允许向下依赖 `common` / `ai-core`；禁止依赖 master 或 Tauri。

// 测试允许 unwrap 断言；生产代码仍由 workspace lint 禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod agent_events;
pub mod agent_liveness;
pub mod agents;
pub mod corpus_capture;
pub mod database;
pub mod demon;
pub mod events;
pub mod frame_sink;
pub mod logging;
pub mod payload_builder;
pub mod platform;
pub mod shutdown;
pub mod sockets;

pub use agents::{AgentRegistry, DEFAULT_MAX_REGISTERED_AGENTS, Job, PivotInfo, QueuedJob};
pub use corpus_capture::CorpusCapture;
pub use database::{
    AgentRepository, Database, DbMasterKey, EcdhRepository, ListenerRepository, LootRepository,
    TeamserverError, TransferRepository,
};
pub use events::{EventBus, EventReceiver};
pub use frame_sink::{FrameSink, FrameSinkStats};
pub use shutdown::{ActiveCallbackGuard, ShutdownController};

/// SmartLink 单进程核心状态容器。
///
/// P1 骨架阶段占位；P3 会填入 cfg / db / bus / agents / jobs / listeners / screen / kb / ai /
/// payloads / shutdown（见 docs/refactor/PLAN-V2-COMPLETE.md §2.3）。
#[derive(Debug, Default)]
pub struct Core {
    /// 占位字段，保证结构体可构造；P3 替换为真实字段。
    _private: (),
}

impl Core {
    /// 创建一个空核心。P1 骨架占位。
    #[must_use]
    pub fn new() -> Self {
        Self { _private: () }
    }
}
