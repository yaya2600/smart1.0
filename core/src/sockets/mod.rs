//! 兼容占位：SOCKS5 / 反向端口转发功能已移除，仅保留空快照类型供事件结构使用。

use crate::{AgentRegistry, EventBus};

/// Agent 的 socket 中继快照。
///
/// SOCKS5 与端口转发已删除，字段保留为空以兼容现有事件 JSON 形状。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentSocketSnapshot {
    /// 反向端口转发展示文本（已无生产者，恒为空）。
    pub port_fwds: Vec<String>,
    /// SOCKS5 服务端监听展示文本（已无生产者，恒为空）。
    pub socks_svr: Vec<String>,
    /// SOCKS5 客户端会话展示文本（已无生产者，恒为空）。
    pub socks_cli: Vec<String>,
}

/// 兼容占位管理器：socket 中继已移除，清理接口保持无操作。
#[derive(Clone, Debug, Default)]
pub struct SocketRelayManager;

impl SocketRelayManager {
    /// 创建空管理器。
    #[must_use]
    pub fn new(_registry: AgentRegistry, _events: EventBus) -> Self {
        Self
    }

    /// Agent 下线时清理中继状态；当前没有中继状态需要清理。
    pub async fn remove_agent(&self, _agent_id: u32) -> bool {
        false
    }

    /// 清理失活 Agent 的中继状态；当前没有状态需要清理。
    pub async fn prune_stale_agents(&self) -> usize {
        0
    }
}
