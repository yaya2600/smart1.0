//! 操作员 WebSocket 路由、升级处理与单连接事件循环。
//!
//! 单机单用户模式下没有登录、令牌与会话表：连接一建立就视为本地操作员，
//! 随后推送一次快照，进入“收命令 / 推事件”的双向循环。这里是把监听器、
//! 代理、命令分发与退出信号串起来的唯一入口。

use std::net::{IpAddr, SocketAddr};

use axum::{
    Router,
    extract::{
        ConnectInfo, FromRef, State,
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    },
    response::IntoResponse,
    routing::get,
};
use red_cell_common::operator::OperatorMessage;
use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

use super::connection::{
    DisconnectKind, LOCAL_OPERATOR_NAME, LocalOperator, OPERATOR_MAX_MESSAGE_SIZE,
    OperatorConnectionManager, SocketLoopControl, send_operator_message,
};
use super::dispatch::dispatch_operator_command;
use super::events::{chat_presence_event, teamserver_shutdown_event};
use super::lifecycle::cleanup_connection;
use super::snapshot::send_session_snapshot;
use crate::{
    AgentRegistry, Database, EventBus, ListenerManager, PayloadBuilderService, ShutdownController,
    SocketRelayManager,
};

/// 在根路径 `/` 注册与 Havoc 兼容的操作员 WebSocket 端点。
pub fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    EventBus: FromRef<S>,
    ListenerManager: FromRef<S>,
    AgentRegistry: FromRef<S>,
    SocketRelayManager: FromRef<S>,
    PayloadBuilderService: FromRef<S>,
    OperatorConnectionManager: FromRef<S>,
    Database: FromRef<S>,
    ShutdownController: FromRef<S>,
{
    Router::new().route("/", get(websocket_handler::<S>))
}

/// 把 `/` 上的 HTTP 请求升级为操作员 WebSocket 连接。
#[instrument(skip(state, websocket))]
pub async fn websocket_handler<S>(
    State(state): State<S>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    websocket: WebSocketUpgrade,
) -> impl IntoResponse
where
    S: Clone + Send + Sync + 'static,
    EventBus: FromRef<S>,
    ListenerManager: FromRef<S>,
    AgentRegistry: FromRef<S>,
    SocketRelayManager: FromRef<S>,
    PayloadBuilderService: FromRef<S>,
    OperatorConnectionManager: FromRef<S>,
    Database: FromRef<S>,
    ShutdownController: FromRef<S>,
{
    websocket
        .max_message_size(OPERATOR_MAX_MESSAGE_SIZE)
        .on_upgrade(move |socket| handle_operator_socket(state, socket, addr.ip()))
}

/// 单条操作员连接的完整生命周期：登记 → 快照 → 收命令/推事件 → 清理。
async fn handle_operator_socket<S>(state: S, mut socket: WebSocket, client_ip: IpAddr)
where
    S: Clone + Send + Sync + 'static,
    EventBus: FromRef<S>,
    ListenerManager: FromRef<S>,
    AgentRegistry: FromRef<S>,
    SocketRelayManager: FromRef<S>,
    PayloadBuilderService: FromRef<S>,
    OperatorConnectionManager: FromRef<S>,
    Database: FromRef<S>,
    ShutdownController: FromRef<S>,
{
    let connection_id = Uuid::new_v4();
    let connections = OperatorConnectionManager::from_ref(&state);
    let event_bus = EventBus::from_ref(&state);
    let shutdown = ShutdownController::from_ref(&state);

    // 正在退出时不再接受新连接，先告知对方再关帧。
    if shutdown.is_shutting_down() {
        if let Err(e) = send_operator_message(&mut socket, &teamserver_shutdown_event()).await {
            debug!(%e, "shutdown: failed to send shutdown event to connecting operator");
        }
        if let Err(e) = socket.send(WsMessage::Close(None)).await {
            debug!(%e, "shutdown: failed to send close frame to connecting operator");
        }
        return;
    }

    connections.register(connection_id, client_ip).await;
    let operator = LocalOperator::local(connection_id);

    // 首个连接上线时广播一次在线状态，供前端操作员面板显示。
    if connections.connection_count().await == 1 {
        event_bus.broadcast(chat_presence_event(LOCAL_OPERATOR_NAME, true));
    }

    info!(
        %connection_id,
        %client_ip,
        "operator websocket connected"
    );

    let mut event_receiver = event_bus.subscribe();
    if let Err(error) = send_session_snapshot(
        &mut socket,
        &event_bus,
        &ListenerManager::from_ref(&state),
        &AgentRegistry::from_ref(&state),
        &SocketRelayManager::from_ref(&state),
    )
    .await
    {
        warn!(%connection_id, %error, "failed to synchronize operator session state");
        cleanup_connection(&connections, &event_bus, connection_id, DisconnectKind::Error).await;
        return;
    }

    // 退出信号只通知一次，后续分支共用同一个 future。
    let shutdown_signal = shutdown.notified();
    tokio::pin!(shutdown_signal);

    let disconnect_kind = 'recv: loop {
        tokio::select! {
            _ = &mut shutdown_signal => {
                if let Err(e) = send_operator_message(&mut socket, &teamserver_shutdown_event()).await {
                    debug!(%e, "shutdown: failed to send shutdown event to operator");
                }
                if let Err(e) = socket.send(WsMessage::Close(None)).await {
                    debug!(%e, "shutdown: failed to send close frame to operator");
                }
                break 'recv DisconnectKind::ServerShutdown;
            }
            incoming = socket.recv() => {
                match handle_incoming_frame(&state, &mut socket, &operator, incoming).await {
                    Ok(SocketLoopControl::Continue) => {}
                    Ok(SocketLoopControl::Break) => break 'recv DisconnectKind::CleanClose,
                    Err(()) => break 'recv DisconnectKind::Error,
                }
            }
            event = event_receiver.recv() => {
                let Some(event) = event else {
                    break 'recv DisconnectKind::ServerShutdown;
                };

                // 单机单用户：事件全量转发，不再做按操作员的可见性过滤。
                if send_operator_message(&mut socket, &event).await.is_err() {
                    break 'recv DisconnectKind::Error;
                }
            }
        }
    };

    cleanup_connection(&connections, &event_bus, connection_id, disconnect_kind).await;
}

/// 处理一帧入站消息。
///
/// 文本帧按 `OperatorMessage` 解析后交给分发层；其余控制帧就地应答或忽略。
async fn handle_incoming_frame<S>(
    state: &S,
    socket: &mut WebSocket,
    operator: &LocalOperator,
    incoming: Option<Result<WsMessage, axum::Error>>,
) -> Result<SocketLoopControl, ()>
where
    S: Clone + Send + Sync + 'static,
    EventBus: FromRef<S>,
    ListenerManager: FromRef<S>,
    AgentRegistry: FromRef<S>,
    SocketRelayManager: FromRef<S>,
    PayloadBuilderService: FromRef<S>,
    Database: FromRef<S>,
    ShutdownController: FromRef<S>,
{
    match incoming {
        Some(Ok(WsMessage::Text(payload))) => {
            let message = match serde_json::from_str::<OperatorMessage>(payload.as_str()) {
                Ok(message) => message,
                Err(error) => {
                    warn!(
                        connection_id = %operator.connection_id,
                        %error,
                        "failed to parse operator websocket message"
                    );
                    if let Err(e) = socket.send(WsMessage::Close(None)).await {
                        debug!(%e, "failed to send close frame after parse error");
                    }
                    return Err(());
                }
            };

            debug!(
                connection_id = %operator.connection_id,
                event = ?message.event_code(),
                "dispatching operator websocket command"
            );
            dispatch_operator_command(state, operator, message).await;
            Ok(SocketLoopControl::Continue)
        }
        Some(Ok(WsMessage::Close(_))) => Ok(SocketLoopControl::Break),
        Some(Ok(WsMessage::Ping(payload))) => {
            if socket.send(WsMessage::Pong(payload)).await.is_err() {
                return Err(());
            }
            Ok(SocketLoopControl::Continue)
        }
        Some(Ok(WsMessage::Pong(_))) | Some(Ok(WsMessage::Binary(_))) => {
            Ok(SocketLoopControl::Continue)
        }
        Some(Err(error)) => {
            warn!(
                connection_id = %operator.connection_id,
                %error,
                "operator websocket receive loop failed"
            );
            Err(())
        }
        // 连接已被对端关闭。
        None => Ok(SocketLoopControl::Break),
    }
}
