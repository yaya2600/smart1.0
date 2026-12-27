use crate::{AgentRegistry, Database, EventBus, SocketRelayManager};

use super::download::DownloadTracker;

/// Default maximum pivot-chain dispatch depth used when no profile override is present.
pub const DEFAULT_MAX_PIVOT_CHAIN_DEPTH: usize = 10;

/// 构建内置命令处理器所需的依赖集合（注册表、事件总线、数据库、socket 中继、下载追踪器及 pivot 限制）。
#[derive(Clone)]
pub struct BuiltinHandlerDependencies {
    pub(super) registry: AgentRegistry,
    pub(super) events: EventBus,
    pub(super) database: Database,
    pub(super) sockets: SocketRelayManager,
    pub(super) downloads: DownloadTracker,
    /// Pivot dispatch nesting depth captured at handler-registration time.
    pub(super) pivot_dispatch_depth: usize,
    /// Configured maximum allowed pivot dispatch nesting depth.
    pub(super) max_pivot_chain_depth: usize,
}
