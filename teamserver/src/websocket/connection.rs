//! 操作员 WebSocket 的连接登记与发送辅助。
//!
//! 单机单用户模式下不存在登录、身份协商与多操作员表：每个连上来的
//! WebSocket 都直接记为本地操作员。此模块只保留“有多少条连接”“往连接
//! 里写一条 OperatorMessage”这类最小职责。

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;

use time::OffsetDateTime;

use axum::extract::ws::{Message as WsMessage, WebSocket};
use red_cell_common::operator::OperatorMessage;
use thiserror::Error;
use tokio::sync::RwLock;
use uuid::Uuid;

/// 单条操作员 WebSocket 消息允许的最大字节数。
///
/// 取值 1 MiB：足够承载一次命令输出或文件分片，同时挡住明显异常的
/// 巨型帧，避免单个客户端把 teamserver 内存打满。
pub(super) const OPERATOR_MAX_MESSAGE_SIZE: usize = 1024 * 1024;

/// 本地操作员的固定用户名。
///
/// 单机模式下所有连接都归同一个身份，前端展示与日志统一用它。
pub(super) const LOCAL_OPERATOR_NAME: &str = "local";

// ── 连接登记 ────────────────────────────────────────────────────────────────

/// 一条当前存活的操作员连接摘要。
#[derive(Debug, Clone)]
pub struct ActiveOperatorInfo {
    /// 操作员用户名，单机模式下恒为 [`LOCAL_OPERATOR_NAME`]。
    pub username: String,
    /// WebSocket 建立时刻（UTC）。
    pub connect_time: OffsetDateTime,
    /// 对端 IP 地址。
    pub remote_addr: IpAddr,
}

/// 记录当前打开的操作员 WebSocket，用于健康检查与关闭时清理。
#[derive(Debug, Clone, Default)]
pub struct OperatorConnectionManager {
    /// 连接 ID 到连接信息的映射；连接断开时按 ID 精确删除。
    connections: Arc<RwLock<BTreeMap<Uuid, OperatorConnection>>>,
}

impl OperatorConnectionManager {
    /// 建一个空连接表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前打开的 WebSocket 连接数。
    pub async fn connection_count(&self) -> usize {
        self.connections.read().await.len()
    }

    /// 返回所有存活连接的摘要。
    ///
    /// 单机模式下没有“未认证连接”，登记即代表可用的本地操作员。
    pub async fn active_operators(&self) -> Vec<ActiveOperatorInfo> {
        self.connections
            .read()
            .await
            .values()
            .map(|connection| ActiveOperatorInfo {
                username: connection.username.clone(),
                connect_time: connection.connect_time,
                remote_addr: connection.remote_addr,
            })
            .collect()
    }

    /// 登记一条新连接。连接建立时立即完成，不再等待任何认证帧。
    pub(crate) async fn register(&self, id: Uuid, remote_addr: IpAddr) {
        self.connections.write().await.insert(
            id,
            OperatorConnection {
                username: LOCAL_OPERATOR_NAME.to_owned(),
                connect_time: OffsetDateTime::now_utc(),
                remote_addr,
            },
        );
    }

    /// 删除一条已经断开的连接。
    pub(super) async fn unregister(&self, id: Uuid) {
        self.connections.write().await.remove(&id);
    }
}

/// 内部连接记录，只服务于摘要输出与清理。
#[derive(Debug, Clone)]
struct OperatorConnection {
    /// 固定为本地操作员名。
    username: String,
    /// 连接建立时刻。
    connect_time: OffsetDateTime,
    /// 对端地址，用于日志与健康信息。
    remote_addr: IpAddr,
}

// ── 断开原因 ────────────────────────────────────────────────────────────────

/// WebSocket 操作员连接被关闭的原因。
#[derive(Debug, Clone, Copy)]
pub(super) enum DisconnectKind {
    /// 客户端正常发送了关闭帧。
    CleanClose,
    /// 套接字或协议错误导致断开。
    Error,
    /// teamserver 正在退出，主动终止连接。
    ServerShutdown,
}

impl DisconnectKind {
    /// 返回稳定的字符串标签，供日志与指标使用。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::CleanClose => "clean_close",
            Self::Error => "error",
            Self::ServerShutdown => "server_shutdown",
        }
    }
}

// ── 接收循环控制 ────────────────────────────────────────────────────────────

/// 接收循环读完一帧后的下一步动作。
pub(super) enum SocketLoopControl {
    /// 继续读下一帧。
    Continue,
    /// 结束接收循环。
    Break,
}

// ── 发送错误与辅助 ──────────────────────────────────────────────────────────

/// 往操作员 WebSocket 写消息时可能出现的失败。
#[derive(Debug, Error)]
pub(super) enum SendMessageError {
    /// 消息序列化为 JSON 失败。
    #[error("failed to serialize operator message: {0}")]
    Serialize(#[from] serde_json::Error),
    /// 底层 WebSocket 发送失败。
    #[error("failed to send operator websocket message: {0}")]
    Socket(#[from] axum::Error),
}

/// 把一条 `OperatorMessage` 序列化为 JSON 文本帧并发送。
pub(super) async fn send_operator_message(
    socket: &mut WebSocket,
    message: &OperatorMessage,
) -> Result<(), SendMessageError> {
    let payload = serde_json::to_string(message)?;
    socket.send(WsMessage::Text(payload.into())).await?;
    Ok(())
}
// ── 本地操作员身份 ──────────────────────────────────────────────────────────

/// 单机模式下的本地操作员身份，替代已删除的认证会话。
///
/// 单机单用户不再有登录与令牌：每条操作员连接在建立时即确定身份为
/// [`LOCAL_OPERATOR_NAME`]，命令分发与日志只用到这两个字段。
#[derive(Debug, Clone)]
pub(crate) struct LocalOperator {
    /// 当前 WebSocket 连接 ID，用于日志串联同一条连接的整段生命周期。
    pub connection_id: Uuid,
    /// 操作员用户名，恒为 [`LOCAL_OPERATOR_NAME`]。
    pub username: String,
}

impl LocalOperator {
    /// 按连接 ID 构造本地操作员身份。
    pub(crate) fn local(connection_id: Uuid) -> Self {
        Self { connection_id, username: LOCAL_OPERATOR_NAME.to_owned() }
    }
}

/// 构造单机模式下唯一的操作员摘要。
///
/// 前端仍按 Havoc 的 `InitConnectionInfo` 结构读取操作员列表，这里返回
/// 固定一条本地身份，`Online` 恒为真（只有连上 WebSocket 才会走到这里）。
pub(super) fn local_operator_info() -> red_cell_common::OperatorInfo {
    red_cell_common::OperatorInfo {
        username: LOCAL_OPERATOR_NAME.to_owned(),
        password_hash: None,
        role: Some("Admin".to_owned()),
        online: true,
        last_seen: None,
    }
}
