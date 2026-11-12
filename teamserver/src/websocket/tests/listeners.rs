//! Listener-lifecycle WebSocket tests: create/start/stop/delete broadcast and
//! persistence across the operator WebSocket, including remove/edit paths.

use red_cell_common::operator::OperatorMessage;

use super::{
    TestState, listener_mark_message, listener_new_message, listener_remove_message, login,
    read_operator_message, sample_listener_info, spawn_server,
};

#[tokio::test]
async fn websocket_listener_commands_broadcast_and_persist_state() {
    let state = TestState::new().await;
    let listeners = state.listeners.clone();
    // Login each socket immediately after connecting to avoid the 5-second
    // unauthenticated-connection timeout firing while the other login round-trip
    // is in flight under heavy parallel-test load.
    let (mut sender, server) = spawn_server(state.clone()).await;
    login(&mut sender, "operator", "password1234").await;
    let (mut observer, _) = spawn_server(state).await;
    login(&mut observer, "operator", "password1234").await;

    sender
        .send_text(listener_new_message(
            "operator",
            sample_listener_info("alpha", "Online", 0),
            false,
        ))
        .await;

    let created = read_operator_message(&mut observer).await;
    let OperatorMessage::ListenerNew(message) = created else {
        panic!("expected listener create broadcast");
    };
    assert_eq!(message.head.user, "operator");
    assert_eq!(message.info.name.as_deref(), Some("alpha"));

    let started = read_operator_message(&mut observer).await;
    let OperatorMessage::ListenerMark(message) = started else {
        panic!("expected listener start broadcast");
    };
    assert_eq!(message.info.name, "alpha");
    assert_eq!(message.info.mark, "Online");
    assert_eq!(
        listeners.summary("alpha").await.expect("listener should exist").state.status,
        crate::ListenerStatus::Running
    );

    sender.send_text(listener_mark_message("operator", "alpha", "stopped")).await;

    let stopped = read_operator_message(&mut observer).await;
    let OperatorMessage::ListenerMark(message) = stopped else {
        panic!("expected listener stop broadcast");
    };
    assert_eq!(message.info.name, "alpha");
    assert_eq!(message.info.mark, "Offline");
    assert_eq!(
        listeners.summary("alpha").await.expect("listener should exist").state.status,
        crate::ListenerStatus::Stopped
    );

    sender.send_text(listener_remove_message("operator", "alpha")).await;

    let removed = read_operator_message(&mut observer).await;
    let OperatorMessage::ListenerRemove(message) = removed else {
        panic!("expected listener delete broadcast");
    };
    assert_eq!(message.info.name, "alpha");
    assert!(listeners.summary("alpha").await.is_err());

    sender.close().await;
    observer.close().await;
    server.abort();
}
