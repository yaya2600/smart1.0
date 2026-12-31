//! Read-only queries on the agent registry: fetching snapshots of individual
//! agents, listing the full or active population, and resolving the listener
//! that accepted a given session.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use red_cell_common::AgentRecord;
use tracing::instrument;

use super::{AgentEntry, AgentRegistry};

/// 会话所属的 Agent 家族。
///
/// 取值只用于界面展示和「卸载方式」分派：
/// - Demon / Archon 是 C/ASM 系，Demon 源码冻结、Archon 支持 3010；
/// - Phantom 是 Linux Rust Agent；
/// - Specter 是 Windows Rust Agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    /// 原版 Havoc Demon：只认 0xDEADBEEF、legacy CTR，没有卸载命令。
    Demon,
    /// Demon 的 C/ASM 分支：首次回连后带 archon_magic。
    Archon,
    /// Linux Rust Agent：ECDH 传输，且可执行文件路径是 POSIX 绝对路径。
    Phantom,
    /// Windows Rust Agent：ECDH 传输，可执行文件路径是 Windows 路径。
    Specter,
}

/// 列表查询返回的运行时元信息行：记录、监听器、家族、持久化方式与最近观测链路延迟。
pub type AgentRuntimeRow =
    (AgentRecord, String, AgentKind, Vec<String>, Option<(u32, &'static str)>);

impl AgentKind {
    /// 转成 REST/前端使用的固定字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Demon => "Demon",
            Self::Archon => "Archon",
            Self::Phantom => "Phantom",
            Self::Specter => "Specter",
        }
    }
}

/// 只凭可执行文件路径区分两个 Rust Agent 家族。
///
/// Phantom 只编译到 Linux，`current_exe()` 一定以 `/` 开头；
/// Specter 只编译到 Windows，路径带盘符或反斜杠。
fn rust_agent_kind(process_path: &str) -> AgentKind {
    if process_path.starts_with('/') { AgentKind::Phantom } else { AgentKind::Specter }
}

/// 根据记录里的静态字段和注册表里的传输标志推断 Agent 家族。
///
/// 判定顺序很重要：
/// 1. `archon_magic` 是 Archon 首次回连时写入的，最可靠，必须先判；
/// 2. ECDH 只有 Rust Agent 使用，再按可执行文件路径区分 Linux/Windows；
/// 3. 缺少 ECDH 标记的历史记录按路径兜底区分 Phantom/Specter。
pub(super) fn classify_agent(info: &AgentRecord, ecdh_transport: bool) -> AgentKind {
    if info.archon_magic.is_some() {
        return AgentKind::Archon;
    }
    if ecdh_transport {
        return rust_agent_kind(&info.process_path);
    }
    if info.process_path.starts_with('/') { AgentKind::Phantom } else { AgentKind::Archon }
}

impl AgentRegistry {
    /// Fetch a cloned snapshot of an agent by identifier.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn get(&self, agent_id: u32) -> Option<AgentRecord> {
        let entry = self.entry(agent_id).await?;
        let info = entry.info.read().await;
        Some(info.clone())
    }

    /// Return all agents that are still marked active.
    #[instrument(skip(self))]
    pub async fn list_active(&self) -> Vec<AgentRecord> {
        let entries = self.entries.read().await;
        let handles: Vec<_> = entries.values().cloned().collect();
        drop(entries);

        let mut agents = Vec::new();
        for handle in handles {
            let info = handle.info.read().await;
            if info.active {
                agents.push(info.clone());
            }
        }
        agents.sort_by_key(|agent| agent.agent_id);
        agents
    }

    /// Return all tracked agents, including inactive historical entries.
    #[instrument(skip(self))]
    pub async fn list(&self) -> Vec<AgentRecord> {
        let entries = self.entries.read().await;
        let handles: Vec<_> = entries.values().cloned().collect();
        drop(entries);

        let mut agents = Vec::with_capacity(handles.len());
        for handle in handles {
            let info = handle.info.read().await;
            agents.push(info.clone());
        }

        agents.sort_by_key(|agent| agent.agent_id);
        agents
    }

    /// Return all tracked agents paired with their listener names.
    #[instrument(skip(self))]
    pub async fn list_with_listeners(&self) -> Vec<(AgentRecord, String)> {
        let entries = self.entries.read().await;
        let handles: Vec<_> = entries.values().cloned().collect();
        drop(entries);

        let mut agents = Vec::with_capacity(handles.len());
        for handle in handles {
            let info = handle.info.read().await;
            let listener = handle.listener_name.read().await;
            agents.push((info.clone(), listener.clone()));
        }

        agents.sort_by_key(|(agent, _)| agent.agent_id);
        agents
    }

    /// Return all tracked agents with listener name and inferred Agent family.
    ///
    /// 这条查询专门服务 REST 会话列表：界面需要家族字段决定「卸载」按钮
    /// 走 3010 还是走「结束会话 + 移除记录」，不能再靠进程名猜。
    #[instrument(skip(self))]
    pub async fn list_with_listeners_and_kind(&self) -> Vec<(AgentRecord, String, AgentKind)> {
        let entries = self.entries.read().await;
        let handles: Vec<_> = entries.values().cloned().collect();
        drop(entries);

        let mut agents = Vec::with_capacity(handles.len());
        for handle in handles {
            let info = handle.info.read().await;
            let listener = handle.listener_name.read().await;
            let ecdh = handle.ecdh_transport.load(Ordering::Relaxed);
            let kind = classify_agent(&info, ecdh);
            agents.push((info.clone(), listener.clone(), kind));
        }

        agents.sort_by_key(|(agent, _, _)| agent.agent_id);
        agents
    }

    /// 返回全部 agent 快照及监听器、家族、持久化状态与内存态延迟。
    #[instrument(skip(self))]
    pub async fn list_with_runtime_meta(&self) -> Vec<AgentRuntimeRow> {
        let entries = self.entries.read().await;
        let handles: Vec<_> = entries.values().cloned().collect();
        drop(entries);

        let mut agents = Vec::with_capacity(handles.len());
        for handle in handles {
            let info = handle.info.read().await;
            let listener = handle.listener_name.read().await;
            let ecdh = handle.ecdh_transport.load(Ordering::Relaxed);
            let kind = classify_agent(&info, ecdh);
            let persistence = handle.persistence.read().await.clone();
            let rtt_ms = *handle.last_rtt_ms.lock().await;
            agents.push((info.clone(), listener.clone(), kind, persistence, rtt_ms));
        }

        agents.sort_by_key(|(agent, _, _, _, _)| agent.agent_id);
        agents
    }

    /// Return the inferred family for a single agent.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn agent_kind(&self, agent_id: u32) -> Option<AgentKind> {
        let entry = self.entry(agent_id).await?;
        let info = entry.info.read().await;
        let ecdh = entry.ecdh_transport.load(Ordering::Relaxed);
        Some(classify_agent(&info, ecdh))
    }

    /// 判断该 agent 的内层命令载荷是否按大端编码。
    ///
    /// 解析回调时必须用正确的字节序，否则 `PackageAddInt32` 写出的字段会被
    /// 读成倒序数值（实测 Archon 的 FS_UPLOAD 子命令 3 被读成 0x03000000）。
    /// 判定顺序：`archon_magic` 非空 ⇒ Archon（大端）；其余 Rust agent 小端。
    pub async fn payload_is_big_endian(&self, agent_id: u32) -> bool {
        let Some(entry) = self.entry(agent_id).await else {
            // 未知 agent 由后续解析报错处理，这里沿用历史默认（大端）。
            return true;
        };
        entry.info.read().await.archon_magic.is_some()
    }

    /// Return the listener that accepted the current or most recent session.
    #[instrument(skip(self), fields(agent_id = format_args!("0x{:08X}", agent_id)))]
    pub async fn listener_name(&self, agent_id: u32) -> Option<String> {
        let entry = self.entry(agent_id).await?;
        let listener_name = entry.listener_name.read().await;
        Some(listener_name.clone())
    }

    pub(super) async fn entry(&self, agent_id: u32) -> Option<Arc<AgentEntry>> {
        let entries = self.entries.read().await;
        entries.get(&agent_id).cloned()
    }
}
