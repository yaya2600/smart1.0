//! 远程会话层集成测试（Zeno 工位）。
//!
//! 只压内存态对象：不建真实 SSH/RDP 连接、不碰数据库、不写磁盘。
//! 覆盖 `RemoteManager` 的分配 / 状态机 / 列表 / 删除语义，以及
//! `RdpRegistry` 对未知会话的幂等关闭与空帧返回。

use smartlink_core::remote::{
    RdpRegistry, RemoteManager, RemoteProtocol, RemoteSessionId, SessionState,
};

/// SSH 默认端口。
const SSH_PORT: u16 = 22;
/// RDP 默认端口。
const RDP_PORT: u16 = 3389;
/// 新建管理器的首个会话 id（next_id 从 1 起，0 是“无会话”哨兵）。
const FIRST_ID: u64 = 1;
/// 第二个会话 id。
const SECOND_ID: u64 = 2;
/// 第三个会话 id。
const THIRD_ID: u64 = 3;
/// 会话表里必然不存在的 id（远大于任何一次小规模分配）。
const UNKNOWN_MANAGER_ID: u64 = 9_999;
/// RDP 连接表里必然不存在的 id。
const UNKNOWN_RDP_ID: u64 = 7_777;
/// 列表用例要分配的会话条数。
const SESSION_COUNT: usize = 3;

/// SSH 测试主机（文档保留网段，不会出网）。
const SSH_HOST: &str = "10.0.0.1";
/// RDP 测试主机。
const RDP_HOST: &str = "10.0.0.2";
/// 第三台测试主机。
const ALT_HOST: &str = "10.0.0.3";
/// 展示标题样例。
const TITLE: &str = "zeno@lab";

/// 1. 分配返回唯一 id，`get` 能原样取回全部字段，初始状态固定为“连接中”。
#[test]
fn allocate_returns_unique_ids_and_get_roundtrips() {
    let manager = RemoteManager::new();
    assert_eq!(manager.count(), 0, "新建管理器应为空表");

    let first =
        manager.allocate(RemoteProtocol::Ssh, SSH_HOST.to_owned(), SSH_PORT, TITLE.to_owned());
    let second =
        manager.allocate(RemoteProtocol::Rdp, RDP_HOST.to_owned(), RDP_PORT, TITLE.to_owned());

    assert_ne!(first, second, "两次分配必须拿到不同 id");
    assert_eq!(first.get(), FIRST_ID, "首条会话 id 应为 1");
    assert_eq!(second.get(), SECOND_ID, "第二条会话 id 应为 2");

    let info = manager.get(first).expect("已分配会话必须能取回");
    assert_eq!(info.id, first);
    assert_eq!(info.protocol, RemoteProtocol::Ssh);
    assert_eq!(info.host, SSH_HOST);
    assert_eq!(info.port, SSH_PORT);
    assert_eq!(info.title, TITLE);
    assert_eq!(info.state, SessionState::Connecting, "allocate 后初始状态必须是 Connecting");

    // 快照是克隆副本：创建时刻不可变，重复读取必须一致。
    let again = manager.get(first).expect("同一会话可重复取回");
    assert_eq!(again.started_at_ms, info.started_at_ms, "started_at_ms 创建后不可变");
}

/// 2. 四个状态枚举值逐个写入都能读回一致，前端文案与契约一致。
#[test]
fn set_state_roundtrips_every_variant() {
    let manager = RemoteManager::new();
    let id = manager.allocate(RemoteProtocol::Ssh, SSH_HOST.to_owned(), SSH_PORT, TITLE.to_owned());

    let cases = [
        (SessionState::Connecting, "connecting"),
        (SessionState::Ready, "ready"),
        (SessionState::Closed, "closed"),
        (SessionState::Failed, "failed"),
    ];
    for (state, text) in cases {
        assert!(manager.set_state(id, state), "状态 {text} 写入应返回 true");
        assert_eq!(manager.state(id), Some(state), "state 读回必须与写入一致：{text}");
        assert_eq!(manager.get(id).expect("会话存在").state, state, "快照状态必须同步：{text}");
        assert_eq!(state.as_str(), text, "前端文案必须与契约一致：{text}");
    }

    // 终态分类只是纯函数判断，不参与写入校验。
    assert!(!SessionState::Connecting.is_terminal(), "Connecting 不是终态");
    assert!(!SessionState::Ready.is_terminal(), "Ready 不是终态");
    assert!(SessionState::Closed.is_terminal(), "Closed 是终态");
    assert!(SessionState::Failed.is_terminal(), "Failed 是终态");
}

/// 3. `list` 覆盖全部已分配会话，并按 id 升序返回。
#[test]
fn list_contains_all_allocated_sessions_in_id_order() {
    let manager = RemoteManager::new();
    let first =
        manager.allocate(RemoteProtocol::Ssh, SSH_HOST.to_owned(), SSH_PORT, TITLE.to_owned());
    let second =
        manager.allocate(RemoteProtocol::Rdp, RDP_HOST.to_owned(), RDP_PORT, TITLE.to_owned());
    let third =
        manager.allocate(RemoteProtocol::Ssh, ALT_HOST.to_owned(), SSH_PORT, TITLE.to_owned());

    let listed = manager.list();
    assert_eq!(listed.len(), SESSION_COUNT, "list 必须覆盖全部会话");
    assert_eq!(manager.count(), SESSION_COUNT, "count 必须与 list 长度一致");

    let ids: Vec<u64> = listed.iter().map(|info| info.id.get()).collect();
    assert_eq!(ids, vec![FIRST_ID, SECOND_ID, THIRD_ID], "BTreeMap 保证 list 按 id 升序");
    assert_eq!(listed[0].id, first);
    assert_eq!(listed[1].id, second);
    assert_eq!(listed[2].id, third);
    assert_eq!(listed[1].protocol, RemoteProtocol::Rdp, "协议字段不得串行");
    assert_eq!(listed[2].host, ALT_HOST, "主机字段不得串行");
}

/// 4. `remove` 之后 `get` 返回 None，`list` 不再包含该 id，其余会话保留。
#[test]
fn remove_hides_session_from_get_and_list() {
    let manager = RemoteManager::new();
    let kept =
        manager.allocate(RemoteProtocol::Ssh, SSH_HOST.to_owned(), SSH_PORT, TITLE.to_owned());
    let dropped =
        manager.allocate(RemoteProtocol::Rdp, RDP_HOST.to_owned(), RDP_PORT, TITLE.to_owned());

    assert!(manager.remove(dropped), "已存在会话删除应返回 true");
    assert!(manager.get(dropped).is_none(), "删除后 get 必须返回 None");
    assert_eq!(manager.state(dropped), None, "删除后 state 必须返回 None");
    assert_eq!(manager.count(), 1, "删除后计数应减一");

    let listed = manager.list();
    assert_eq!(listed.len(), 1);
    assert!(!listed.iter().any(|info| info.id == dropped), "list 不得再含已删除 id");
    assert_eq!(listed[0].id, kept, "未删除会话必须保留");
}

/// 5. 删除不存在的 id 返回 false 且不 panic，也不影响后续分配。
#[test]
fn remove_unknown_id_is_idempotent() {
    let manager = RemoteManager::new();
    let unknown = RemoteSessionId(UNKNOWN_MANAGER_ID);

    assert!(!manager.remove(unknown), "删除不存在的会话应返回 false");
    assert!(!manager.remove(unknown), "重复删除仍返回 false，且不得 panic");
    assert_eq!(manager.count(), 0, "删除失败不得改变表大小");

    let id = manager.allocate(RemoteProtocol::Ssh, SSH_HOST.to_owned(), SSH_PORT, TITLE.to_owned());
    assert_eq!(id.get(), FIRST_ID, "空表上的首次分配仍应是 1");
}

/// 6. `RdpRegistry::close` 对未知会话返回 Ok，重复调用同样 Ok（幂等）。
#[tokio::test]
async fn rdp_close_unknown_session_is_ok() {
    let registry = RdpRegistry::new();

    assert!(registry.close(UNKNOWN_RDP_ID).await.is_ok(), "关闭未知会话必须返回 Ok");
    assert!(registry.close(UNKNOWN_RDP_ID).await.is_ok(), "重复关闭仍返回 Ok（幂等）");
    assert!(!registry.is_alive(UNKNOWN_RDP_ID), "未知会话一律视为不存活");
    assert!(registry.frame(UNKNOWN_RDP_ID).is_none(), "关闭后不得凭空产生帧");
}

/// 7. `RdpRegistry::frame` 对未知会话返回 None，不 panic。
#[test]
fn rdp_frame_unknown_session_is_none() {
    let registry = RdpRegistry::new();

    assert!(registry.frame(UNKNOWN_RDP_ID).is_none(), "未知会话必须没有帧");
    assert!(!registry.is_alive(UNKNOWN_RDP_ID), "未知会话必须不存活");
}

/// 8. 状态机：Connecting → Ready → Closed 全程不 panic；
///    源码不做终态守卫，任意回退/越级写入都被接受，语义为“最后写入者胜”。
#[test]
fn state_machine_accepts_out_of_order_writes() {
    let manager = RemoteManager::new();
    let id = manager.allocate(RemoteProtocol::Ssh, SSH_HOST.to_owned(), SSH_PORT, TITLE.to_owned());
    assert_eq!(manager.state(id), Some(SessionState::Connecting), "初始状态必须是 Connecting");

    assert!(manager.set_state(id, SessionState::Ready), "Connecting -> Ready 应成功");
    assert_eq!(manager.state(id), Some(SessionState::Ready));

    assert!(manager.set_state(id, SessionState::Closed), "Ready -> Closed 应成功");
    assert_eq!(manager.state(id), Some(SessionState::Closed));

    // 源码语义：set_state 只查会话存在性，不校验状态迁移，终态回退也会被接受。
    assert!(manager.set_state(id, SessionState::Ready), "Closed -> Ready 源码不拦，写入被接受");
    assert_eq!(manager.state(id), Some(SessionState::Ready), "最后写入者胜");

    // 越到 Failed 再跳回 Connecting 同样被接受，证明不存在隐式状态守卫。
    assert!(manager.set_state(id, SessionState::Failed));
    assert!(manager.set_state(id, SessionState::Connecting));
    assert_eq!(manager.state(id), Some(SessionState::Connecting));

    // 对不存在的会话写入被拒绝，而不是 panic。
    let unknown = RemoteSessionId(UNKNOWN_MANAGER_ID);
    assert!(!manager.set_state(unknown, SessionState::Ready), "未知会话写入应返回 false");
}

/// 9. 新建管理器为空表；对未知会话的 get / state 均返回 None。
#[test]
fn unknown_session_reads_return_none() {
    let manager = RemoteManager::new();
    let unknown = RemoteSessionId(UNKNOWN_MANAGER_ID);

    assert_eq!(manager.count(), 0);
    assert!(manager.list().is_empty(), "新建管理器 list 必须为空");
    assert!(manager.get(unknown).is_none(), "未知会话 get 必须返回 None");
    assert_eq!(manager.state(unknown), None, "未知会话 state 必须返回 None");
}
