//! 新连接建立时的一次性状态同步。
//!
//! 单机单用户没有操作员表与可见性过滤：直接把本地操作员、当前监听器、
//! 最近日志与全部活跃代理推给刚连上的界面。

use axum::extract::ws::WebSocket;
use thiserror::Error;

use super::connection::{SendMessageError, send_operator_message};
use super::events::{agent_snapshot_event, operator_snapshot_event};
use crate::{
    AgentRegistry, EventBus, ListenerEventAction, ListenerManager, SocketRelayManager,
    listener_event_for_action,
};

/// 快照同步过程中可能出现的失败。
#[derive(Debug, Error)]
pub(super) enum SnapshotSyncError {
    /// 往 WebSocket 写消息失败。
    #[error(transparent)]
    Send(#[from] SendMessageError),
    /// 消息序列化为 JSON 失败。
    #[error(transparent)]
    Serialize(#[from] serde_json::Error),
    /// 读取监听器列表失败。
    #[error(transparent)]
    Listener(#[from] crate::ListenerManagerError),
}

/// 向刚建立的连接推送完整状态快照。
pub(super) async fn send_session_snapshot(
    socket: &mut WebSocket,
    events: &EventBus,
    listeners: &ListenerManager,
    registry: &AgentRegistry,
    relay: &SocketRelayManager,
) -> Result<(), SnapshotSyncError> {
    // 单机模式下操作员清单恒为这一条本地身份。
    let operators = vec![super::connection::local_operator_info()];
    send_operator_message(socket, &operator_snapshot_event(operators)?).await?;

    for summary in listeners.list().await?.into_iter() {
        send_operator_message(
            socket,
            &listener_event_for_action("teamserver", &summary, ListenerEventAction::Created),
        )
        .await?;
    }

    for message in events.recent_teamserver_logs() {
        send_operator_message(socket, &message).await?;
    }

    for agent in registry.list_active().await {
        let listener_name = registry.listener_name(agent.agent_id).await;
        let pivots = registry.pivots(agent.agent_id).await;
        let socket_snapshot = relay.agent_socket_snapshot(agent.agent_id).await;
        let display_listener = listener_name.unwrap_or_else(|| "null".to_owned());
        send_operator_message(
            socket,
            &agent_snapshot_event(&display_listener, &agent, &pivots, socket_snapshot),
        )
        .await?;
    }

    Ok(())
}
