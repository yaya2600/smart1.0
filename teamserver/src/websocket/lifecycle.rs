//! 操作员连接清理。

use uuid::Uuid;

use super::connection::{DisconnectKind, LOCAL_OPERATOR_NAME, OperatorConnectionManager};
use super::events::chat_presence_event;
use crate::EventBus;

/// 连接清理：注销连接，并在最后一条连接断开时广播离线状态。
///
/// 单机单用户不再有会话表与按用户的下线去重逻辑：连接数归零即视为离线。
pub(super) async fn cleanup_connection(
    connections: &OperatorConnectionManager,
    events: &EventBus,
    connection_id: Uuid,
    disconnect_kind: DisconnectKind,
) {
    connections.unregister(connection_id).await;
    if connections.connection_count().await == 0 {
        events.broadcast(chat_presence_event(LOCAL_OPERATOR_NAME, false));
    }
    tracing::debug!(%connection_id, kind = disconnect_kind.as_str(), "operator connection cleaned up");
}
