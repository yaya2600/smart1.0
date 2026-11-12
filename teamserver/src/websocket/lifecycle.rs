use uuid::Uuid;

use super::connection::{DisconnectKind, OperatorConnectionManager};
use super::events::chat_presence_event;
use crate::{AuthService, EventBus};

/// 连接清理：移除认证会话、注销连接，并在该用户最后一个会话下线时广播离线事件。
///
/// 审计层已整体移除（D29），此处不再写审计记录，也不接收数据库与 webhook 通知器参数。
pub(super) async fn cleanup_connection(
    auth: &AuthService,
    connections: &OperatorConnectionManager,
    events: &EventBus,
    connection_id: Uuid,
    disconnect_kind: DisconnectKind,
) {
    if let Some(session) = auth.remove_connection(connection_id).await {
        if last_online_session(auth, &session.username).await {
            events.broadcast(chat_presence_event(&session.username, false));
        }
    }
    connections.unregister(connection_id).await;
    tracing::debug!(%connection_id, kind = disconnect_kind.as_str(), "operator connection cleaned up");
}

/// 判断给定用户名是否刚刚建立了唯一一个在线会话（用于上线广播去重）。
pub(super) async fn first_online_session(auth: &AuthService, username: &str) -> bool {
    auth.active_sessions().await.into_iter().filter(|session| session.username == username).count()
        == 1
}

/// 判断给定用户名当前是否已无在线会话（用于下线广播去重）。
pub(super) async fn last_online_session(auth: &AuthService, username: &str) -> bool {
    auth.active_sessions().await.into_iter().all(|session| session.username != username)
}
