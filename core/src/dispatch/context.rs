use crate::{AgentRegistry, Database, EventBus};

use super::download::DownloadTracker;

/// 构建内置命令处理器所需的依赖集合（注册表、事件总线、数据库、下载追踪器）。
#[derive(Clone)]
pub struct BuiltinHandlerDependencies {
    pub(super) registry: AgentRegistry,
    pub(super) events: EventBus,
    pub(super) database: Database,
    pub(super) downloads: DownloadTracker,
}
