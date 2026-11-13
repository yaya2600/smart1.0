//! 操作员连接建立后的状态快照测试。
//!
//! 单机单用户模式没有登录帧与可见性过滤：连接后第一帧是操作员快照，
//! 随后依次是监听器、最近日志与活跃代理。

use red_cell_common::operator::OperatorMessage;

use super::{
    TestState, read_operator_message, read_operator_snapshot, sample_agent, sample_http_listener,
    spawn_server, teamserver_log_event,
};

#[tokio::test]
async fn websocket_sends_session_snapshot() {
    let state = TestState::new().await;
    let registry = state.registry.clone();
    let listeners = state.listeners.clone();
    let events = state.events.clone();
    registry
        .insert_with_listener(sample_agent(0xDEAD_BEEF), "alpha")
        .await
        .expect("agent should insert");
    listeners.create(sample_http_listener("alpha", 0)).await.expect("listener should persist");
    listeners.start("alpha").await.expect("listener should start");
    let expected_log = teamserver_log_event("teamserver", "snapshot entry");
    assert_eq!(events.broadcast(expected_log.clone()), 0);
    let (mut socket, server) = spawn_server(state).await;

    // 第一帧恒为操作员快照，单机模式下只有本地操作员一条。
    read_operator_snapshot(&mut socket).await;

    let listener_event = read_operator_message(&mut socket).await;
    let OperatorMessage::ListenerNew(message) = listener_event else {
        panic!("expected listener snapshot event");
    };
    assert_eq!(message.info.name.as_deref(), Some("alpha"));
    assert_eq!(message.info.status.as_deref(), Some("Online"));

    assert_eq!(read_operator_message(&mut socket).await, expected_log);

    let agent_event = read_operator_message(&mut socket).await;
    let OperatorMessage::AgentNew(message) = agent_event else {
        panic!("expected agent snapshot event");
    };
    assert_eq!(message.info.name_id, "DEADBEEF");
    assert_eq!(message.info.listener, "alpha");
    assert_eq!(message.info.magic_value, "deadbeef");
    let encoded = serde_json::to_value(&message.info).expect("agent snapshot should serialize");
    assert!(encoded.get("Encryption").is_none());

    socket.close().await;
    server.abort();
}

#[tokio::test]
async fn websocket_session_snapshot_includes_agent_pivot_chain() {
    let state = TestState::new().await;
    let registry = state.registry.clone();
    registry.insert(sample_agent(0x0102_0304)).await.expect("parent should insert");
    registry.insert(sample_agent(0x1112_1314)).await.expect("child should insert");
    registry.add_link(0x0102_0304, 0x1112_1314).await.expect("pivot link should insert");
    let (mut socket, server) = spawn_server(state).await;

    read_operator_snapshot(&mut socket).await;

    let parent_event = read_operator_message(&mut socket).await;
    let OperatorMessage::AgentNew(parent_message) = parent_event else {
        panic!("expected parent snapshot event");
    };
    assert_eq!(parent_message.info.name_id, "01020304");
    assert!(parent_message.info.pivots.parent.is_none());
    assert_eq!(parent_message.info.pivots.links, vec!["11121314".to_owned()]);

    let child_event = read_operator_message(&mut socket).await;
    let OperatorMessage::AgentNew(child_message) = child_event else {
        panic!("expected child snapshot event");
    };
    assert_eq!(child_message.info.name_id, "11121314");
    assert_eq!(child_message.info.pivots.parent.as_deref(), Some("01020304"));
    assert_eq!(child_message.info.pivot_parent, "01020304");

    socket.close().await;
    server.abort();
}

#[tokio::test]
async fn websocket_snapshot_includes_persisted_offline_listeners() {
    let state = TestState::new().await;
    let listeners = state.listeners.clone();
    listeners
        .create(sample_http_listener("offline-alpha", 0))
        .await
        .expect("listener should persist");
    let (mut socket, server) = spawn_server(state).await;

    read_operator_snapshot(&mut socket).await;

    let listener_event = read_operator_message(&mut socket).await;
    let OperatorMessage::ListenerNew(message) = listener_event else {
        panic!("expected listener snapshot event");
    };
    assert_eq!(message.info.name.as_deref(), Some("offline-alpha"));
    assert_eq!(message.info.status.as_deref(), Some("Offline"));

    socket.close().await;
    server.abort();
}
