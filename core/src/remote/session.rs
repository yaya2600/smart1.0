//! 远程会话的公共类型与会话表。
//!
//! 这里只保存跨协议共用的元数据：标识、连接信息、状态机取值。
//! 真正的传输句柄分住在 [`super::ssh_pty`]（PTY 终端）与 [`super::rdp`]
//! （图形通道），各自维护自己的读写缓冲，避免本文件被单一协议拖胖。
//!
//! 会话表只在单进程内存里存在，进程退出即消失；持久化的是目标簿
//! （`targets.rs`）与凭据保险箱（`vault.rs`），两者不与本表混用。

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::watch;

/// 远程会话使用的协议。
///
/// 两种协议的生命周期差异很大（SSH 是字节流 + PTY，RDP 是图形帧 + 输入事件），
/// 因此上层必须能区分，不能只靠端口猜。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteProtocol {
    /// SSH 终端会话：字符界面、PTY、命令通道。
    Ssh,
    /// RDP 图形桌面会话：位图帧 + 键鼠输入事件。
    Rdp,
}

impl RemoteProtocol {
    /// 前端契约里的协议文案（`remoteApi.ts` 的 `RemoteProtocol` 联合类型）。
    pub fn as_str(self) -> &'static str {
        match self {
            RemoteProtocol::Ssh => "ssh",
            RemoteProtocol::Rdp => "rdp",
        }
    }
}

/// 远程会话的进程内唯一标识。
///
/// 用自增 u64 而不是字符串 UUID：会话表只在单进程内存里存在，
/// 单调递增便于日志排查与前端稳定排序，也不需要额外的 ID 生成器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteSessionId(pub u64);

impl RemoteSessionId {
    /// 取原始数值，供命令层回传前端。
    pub fn get(self) -> u64 {
        self.0
    }
}

/// 一条远程会话的对外快照。
///
/// 只读快照：前端每次 `list` 拿到的都是新建的副本，不暴露内部可变状态，
/// 后续要更新状态只能经过 [`RemoteManager`] 的方法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSessionInfo {
    /// 会话标识，进程内唯一。
    pub id: RemoteSessionId,
    /// 该会话走 SSH 还是 RDP。
    pub protocol: RemoteProtocol,
    /// 目标主机（域名或 IP 原文，不做解析与规范化）。
    pub host: String,
    /// 目标端口（SSH 默认 22，RDP 默认 3389，由调用方给出）。
    pub port: u16,
    /// 展示用标题：通常是“用户名@主机”或用户自填的备注。
    pub title: String,
    /// 会话当前状态。
    pub state: SessionState,
    /// 会话创建时刻，Unix 毫秒时间戳（UTC），供 UI 算已连接时长。
    pub started_at_ms: u64,
}

/// 远程会话的状态机取值。
///
/// 只保留四个必要状态：连接中 → 就绪，之后要么正常关闭要么失败。
/// 不引入“重连中”之类的中间态，重连在外层新建一条会话，状态机保持简单。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionState {
    /// 已发起连接、尚未完成握手（SSH 认证中 / RDP 协商中）。
    Connecting,
    /// 握手完成，可以收发数据（SSH 可开 PTY，RDP 可出画面）。
    Ready,
    /// 对端或本地主动正常关闭，会话已不可用。
    Closed,
    /// 连接或运行期出错终止，具体原因见日志（target = `smartlink_remote`）。
    Failed,
}

impl SessionState {
    /// 前端契约里的状态文案（`remoteApi.ts` 的 `RemoteSessionState` 联合类型）。
    pub fn as_str(self) -> &'static str {
        match self {
            SessionState::Connecting => "connecting",
            SessionState::Ready => "ready",
            SessionState::Closed => "closed",
            SessionState::Failed => "failed",
        }
    }

    /// 会话是否已经走到终态，终态不会再回到就绪。
    pub fn is_terminal(self) -> bool {
        matches!(self, SessionState::Closed | SessionState::Failed)
    }
}

/// 终态会话在内存表里的保留时长（毫秒）。
///
/// 前端按秒级轮询会话表：必须让最后一次轮询拿到「已关闭 / 失败」，之后就该消失。
/// 保留 30 秒既够前端收尾，也避免进程长期运行时终态记录无限堆积。
pub const TERMINAL_SESSION_RETENTION_MS: u64 = 30_000;

/// 会话表里的一条元数据；状态单独用 `RwLock`，读多写少。
#[derive(Debug)]
struct SessionMeta {
    /// 建会话时确定的不可变字段。
    info: RemoteSessionInfo,
    /// 当前状态；后台任务结束或命令层主动关闭时改写。
    state: RwLock<SessionState>,
    /// 进入终态的时刻（Unix 毫秒）；非终态为 `None`。
    /// 与 `state` 分开存：状态跃迁要原子写两个值，读侧只关心「什么时候死的」。
    finished_at_ms: RwLock<Option<u64>>,
}

/// 远程会话管理器（元数据层）。
///
/// 不持有 socket，也不 spawn 任务：传输句柄由 `ssh_pty` / `rdp` 各自登记，
/// 本表只负责分配稳定 id、维护状态、给出全量快照，并在每次真实变更时递增版本号通知事件桥。
#[derive(Debug)]
pub struct RemoteManager {
    /// 会话表；BTreeMap 让 `list` 天然按 id 升序，前端标签页顺序稳定。
    sessions: RwLock<BTreeMap<u64, SessionMeta>>,
    /// 下一个会话 id；从 1 开始，0 保留为“无会话”的哨兵值。
    next_id: AtomicU64,
    /// 状态表变更版本号：allocate / set_state(真实变化) / remove / 回收终态时递增，供事件桥实时推 `remote:sessions`。
    changes: watch::Sender<u64>,
}

impl Default for RemoteManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteManager {
    /// 创建一个空的会话管理器。
    pub fn new() -> Self {
        let (changes, _) = watch::channel(0u64);
        Self { sessions: RwLock::new(BTreeMap::new()), next_id: AtomicU64::new(1), changes }
    }

    /// 订阅会话表变更版本号；事件桥据此在每次变更后立刻推送快照，替代前端 1s 轮询。
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// 递增变更版本号（必须在释放 `sessions` 锁之后调用，避免唤醒方回读争锁）。
    fn notify_change(&self) {
        self.changes.send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    /// 分配一个新会话并置为“连接中”，返回其 id。
    ///
    /// 调用方拿到 id 后立刻去建传输；失败时用 [`Self::set_state`] 标 `Failed`，
    /// 让前端事件桥能看到失败而不是无限“连接中”。
    pub fn allocate(
        &self,
        protocol: RemoteProtocol,
        host: String,
        port: u16,
        title: String,
    ) -> RemoteSessionId {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let info = RemoteSessionInfo {
            id: RemoteSessionId(id),
            protocol,
            host,
            port,
            title,
            state: SessionState::Connecting,
            started_at_ms: now_unix_millis(),
        };
        let meta = SessionMeta {
            info,
            state: RwLock::new(SessionState::Connecting),
            finished_at_ms: RwLock::new(None),
        };
        // 锁中毒只可能来自持有者 panic；这里没有跨 await 的临界区，直接恢复旧表即可。
        {
            let mut table = self.sessions.write().unwrap_or_else(|poison| poison.into_inner());
            table.insert(id, meta);
        }
        self.notify_change();
        RemoteSessionId(id)
    }

    /// 改写某条会话的状态；会话不存在返回 `false`。
    ///
    /// 进入终态时记下时刻供 [`Self::list`] 计算保留期；重复写同一个终态不会
    /// 刷新时刻，也不会重复触发变更广播。
    pub fn set_state(&self, id: RemoteSessionId, state: SessionState) -> bool {
        let changed = {
            let table = self.sessions.read().unwrap_or_else(|poison| poison.into_inner());
            let Some(meta) = table.get(&id.0) else {
                return false;
            };
            let mut current = meta.state.write().unwrap_or_else(|poison| poison.into_inner());
            if *current == state {
                return true;
            }
            *current = state;
            let mut finished =
                meta.finished_at_ms.write().unwrap_or_else(|poison| poison.into_inner());
            *finished = if state.is_terminal() { Some(now_unix_millis()) } else { None };
            true
        };
        if changed {
            self.notify_change();
        }
        true
    }

    /// 把「状态还是就绪、传输其实已经没了」的僵尸会话校正为失败。
    ///
    /// 传输层（PTY / RDP）不反向持有会话表：对端断开后它只能把自己的句柄标死，
    /// 没有渠道回写元数据。读侧在取快照前统一对账，避免前端一直显示「已连接」
    /// 却收不到任何数据。`is_alive` 按（协议, 会话号）返回底层传输是否仍可用。
    pub fn reconcile(&self, is_alive: impl Fn(RemoteProtocol, u64) -> bool) {
        // 先只在读锁里收集待改 id，避免持表锁时回调传输层再取锁造成锁序反转。
        let stale: Vec<RemoteSessionId> = {
            let table = self.sessions.read().unwrap_or_else(|poison| poison.into_inner());
            table
                .iter()
                .filter(|(raw_id, meta)| {
                    let state = *meta.state.read().unwrap_or_else(|poison| poison.into_inner());
                    state == SessionState::Ready && !is_alive(meta.info.protocol, **raw_id)
                })
                .map(|(raw_id, _)| RemoteSessionId(*raw_id))
                .collect()
        };
        for id in stale {
            self.set_state(id, SessionState::Failed);
        }
    }

    /// 读某条会话的当前状态；不存在返回 `None`。
    pub fn state(&self, id: RemoteSessionId) -> Option<SessionState> {
        let table = self.sessions.read().unwrap_or_else(|poison| poison.into_inner());
        let meta = table.get(&id.0)?;
        let state = *meta.state.read().unwrap_or_else(|poison| poison.into_inner());
        Some(state)
    }

    /// 取某条会话的快照（状态取最新值）；不存在返回 `None`。
    pub fn get(&self, id: RemoteSessionId) -> Option<RemoteSessionInfo> {
        let table = self.sessions.read().unwrap_or_else(|poison| poison.into_inner());
        let meta = table.get(&id.0)?;
        let mut info = meta.info.clone();
        info.state = *meta.state.read().unwrap_or_else(|poison| poison.into_inner());
        Some(info)
    }

    /// 列出当前所有会话快照，按 id 升序。
    ///
    /// 顺带清掉超过保留期的终态记录：读侧本来就要拿写锁做回收，不必另起清理任务。
    /// 锁序与 [`Self::set_state`] 一致（先表锁、后状态锁），不会死锁。
    pub fn list(&self) -> Vec<RemoteSessionInfo> {
        let now = now_unix_millis();
        let (list, pruned) = {
            let mut table = self.sessions.write().unwrap_or_else(|poison| poison.into_inner());
            let before = table.len();
            table.retain(|_, meta| {
                let state = *meta.state.read().unwrap_or_else(|poison| poison.into_inner());
                let finished =
                    *meta.finished_at_ms.read().unwrap_or_else(|poison| poison.into_inner());
                !terminal_retention_expired(state, finished, now)
            });
            let pruned = table.len() < before;
            let list = table
                .values()
                .map(|meta| {
                    let mut info = meta.info.clone();
                    info.state = *meta.state.read().unwrap_or_else(|poison| poison.into_inner());
                    info
                })
                .collect();
            (list, pruned)
        };
        if pruned {
            self.notify_change();
        }
        list
    }

    /// 从会话表移除一条记录；返回是否真的删掉了。
    ///
    /// 只删元数据，传输句柄由对应后端自己回收（命令层会先调后端 `close`）。
    pub fn remove(&self, id: RemoteSessionId) -> bool {
        let removed = {
            let mut table = self.sessions.write().unwrap_or_else(|poison| poison.into_inner());
            table.remove(&id.0).is_some()
        };
        if removed {
            self.notify_change();
        }
        removed
    }

    /// 当前会话数量，供日志与测试使用。
    pub fn count(&self) -> usize {
        let table = self.sessions.read().unwrap_or_else(|poison| poison.into_inner());
        table.len()
    }
}

/// 终态会话是否已经超过保留期，可以从事务表里删掉。
///
/// 没有终态时刻（正常流程不会出现，除非状态被手工改成终态之外的值）时不删，
/// 交给下一次 [`RemoteManager::set_state`] 补记，宁可多留也不误删。
fn terminal_retention_expired(
    state: SessionState,
    finished_at_ms: Option<u64>,
    now_ms: u64,
) -> bool {
    if !state.is_terminal() {
        return false;
    }
    match finished_at_ms {
        Some(finished) => now_ms.saturating_sub(finished) >= TERMINAL_SESSION_RETENTION_MS,
        None => false,
    }
}

/// 当前 Unix 毫秒时间戳；系统时钟早于 1970 时退化为 0，不 panic。
fn now_unix_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        // 毫秒足够表达 UI 的“已连接时长”，也避免 u128 → u64 溢出担忧。
        let millis = elapsed.as_millis();
        u64::try_from(millis).unwrap_or(u64::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_increments_and_lists_in_order() {
        let manager = RemoteManager::new();
        let first = manager.allocate(RemoteProtocol::Ssh, "10.0.0.1".into(), 22, "a".into());
        let second = manager.allocate(RemoteProtocol::Rdp, "10.0.0.2".into(), 3389, "b".into());
        assert_eq!(first.get(), 1);
        assert_eq!(second.get(), 2);
        let listed = manager.list();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, first);
        assert_eq!(listed[1].protocol, RemoteProtocol::Rdp);
    }

    #[test]
    fn state_transitions_are_visible_in_snapshot() {
        let manager = RemoteManager::new();
        let id = manager.allocate(RemoteProtocol::Ssh, "h".into(), 22, "t".into());
        assert_eq!(manager.state(id), Some(SessionState::Connecting));
        assert!(manager.set_state(id, SessionState::Ready));
        let info = manager.get(id).expect("session exists");
        assert_eq!(info.state, SessionState::Ready);
        assert!(SessionState::Ready.is_terminal() == false);
        assert!(SessionState::Failed.is_terminal());
    }

    #[test]
    fn remove_drops_the_record_and_is_idempotent() {
        let manager = RemoteManager::new();
        let id = manager.allocate(RemoteProtocol::Ssh, "h".into(), 22, "t".into());
        assert!(manager.remove(id));
        assert!(!manager.remove(id));
        assert_eq!(manager.count(), 0);
        assert!(manager.get(id).is_none());
    }

    #[test]
    fn terminal_retention_boundary_is_exclusive_at_30s() {
        assert!(!terminal_retention_expired(SessionState::Ready, None, 1_000_000));
        assert!(!terminal_retention_expired(SessionState::Closed, None, 1_000_000));
        assert!(!terminal_retention_expired(
            SessionState::Failed,
            Some(1_000_000),
            1_000_000 + TERMINAL_SESSION_RETENTION_MS - 1
        ));
        assert!(terminal_retention_expired(
            SessionState::Failed,
            Some(1_000_000),
            1_000_000 + TERMINAL_SESSION_RETENTION_MS
        ));
    }

    #[test]
    fn reconcile_only_fails_ready_sessions_whose_transport_died() {
        let manager = RemoteManager::new();
        let dead = manager.allocate(RemoteProtocol::Ssh, "a".into(), 22, "a".into());
        let live = manager.allocate(RemoteProtocol::Rdp, "b".into(), 3389, "b".into());
        let connecting = manager.allocate(RemoteProtocol::Ssh, "c".into(), 22, "c".into());
        manager.set_state(dead, SessionState::Ready);
        manager.set_state(live, SessionState::Ready);

        manager.reconcile(|protocol, id| {
            // SSH 会话全死、RDP 会话全活；连接中的会话不该被对账逻辑碰到。
            protocol == RemoteProtocol::Rdp || id != dead.get()
        });

        assert_eq!(manager.state(dead), Some(SessionState::Failed));
        assert_eq!(manager.state(live), Some(SessionState::Ready));
        assert_eq!(manager.state(connecting), Some(SessionState::Connecting));
    }

    #[test]
    fn repeated_terminal_state_does_not_refresh_retention_clock() {
        let manager = RemoteManager::new();
        let id = manager.allocate(RemoteProtocol::Ssh, "h".into(), 22, "t".into());
        manager.set_state(id, SessionState::Closed);
        let first = {
            let table = manager.sessions.read().expect("table");
            *table.get(&id.0).expect("meta").finished_at_ms.read().expect("finished")
        };
        assert!(manager.set_state(id, SessionState::Closed));
        let second = {
            let table = manager.sessions.read().expect("table");
            *table.get(&id.0).expect("meta").finished_at_ms.read().expect("finished")
        };
        assert_eq!(first, second, "重复写同一终态不应续命");
    }

    #[test]
    fn list_drops_terminal_sessions_past_retention() {
        let manager = RemoteManager::new();
        let id = manager.allocate(RemoteProtocol::Ssh, "h".into(), 22, "t".into());
        manager.set_state(id, SessionState::Closed);
        {
            let table = manager.sessions.read().expect("table");
            let meta = table.get(&id.0).expect("meta");
            *meta.finished_at_ms.write().expect("finished") =
                Some(now_unix_millis().saturating_sub(TERMINAL_SESSION_RETENTION_MS + 1_000));
        }
        assert!(manager.list().is_empty(), "过期终态不应出现在快照里");
        assert_eq!(manager.count(), 0, "list 顺带回收记录");
    }

    #[test]
    fn protocol_and_state_strings_match_frontend_contract() {
        assert_eq!(RemoteProtocol::Ssh.as_str(), "ssh");
        assert_eq!(RemoteProtocol::Rdp.as_str(), "rdp");
        assert_eq!(SessionState::Connecting.as_str(), "connecting");
        assert_eq!(SessionState::Ready.as_str(), "ready");
        assert_eq!(SessionState::Closed.as_str(), "closed");
        assert_eq!(SessionState::Failed.as_str(), "failed");
    }

    #[test]
    fn change_revision_advances_only_on_real_mutations() {
        let manager = RemoteManager::new();
        let mut rx = manager.subscribe_changes();
        assert_eq!(*rx.borrow(), 0);

        let id = manager.allocate(RemoteProtocol::Ssh, "10.0.0.1".into(), 22, "a".into());
        assert!(rx.has_changed().expect("watch open"));
        assert_eq!(*rx.borrow_and_update(), 1);

        // 写相同状态不触发无效通知
        assert!(manager.set_state(id, SessionState::Connecting));
        assert!(!rx.has_changed().expect("watch open"));

        // 真实跃迁触发通知
        assert!(manager.set_state(id, SessionState::Ready));
        assert!(rx.has_changed().expect("watch open"));
        assert_eq!(*rx.borrow_and_update(), 2);

        // 删除触发通知，幂等再删不触发
        assert!(manager.remove(id));
        assert!(rx.has_changed().expect("watch open"));
        assert_eq!(*rx.borrow_and_update(), 3);
        assert!(!manager.remove(id));
        assert!(!rx.has_changed().expect("watch open"));
    }
}
