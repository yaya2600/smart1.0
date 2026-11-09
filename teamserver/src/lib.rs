//! Red Cell teamserver library components.

// 测试用例大量使用 unwrap 做断言；只在 cfg(test) 编译中放开，生产代码仍禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod agent_events;
mod agent_liveness;
pub mod agents;
pub mod ai;
pub mod api;
pub mod app;
pub mod audit;
pub mod auth;
pub mod corpus_capture;
pub mod database;
pub mod demon;
pub mod dispatch;
pub mod events;
mod image_format;
pub mod listeners;
pub mod mcp;
pub mod metrics;
pub mod normalize;
pub mod payload_builder;
pub mod plugins;
pub(crate) mod rate_limiter;
pub mod rbac;
pub mod screen_stream;
pub mod screen_udp;
pub mod service;
mod session_ws;
pub mod shutdown;
pub mod sockets;
pub mod webhook;
pub mod websocket;

pub use agent_liveness::{AgentLivenessMonitor, spawn_agent_liveness_monitor};
pub use agents::{AgentRegistry, DEFAULT_MAX_REGISTERED_AGENTS, Job, PivotInfo};
pub use api::{
    AdminApiAccess, ApiAuthError, ApiErrorBody, ApiErrorDetail, ApiIdentity, ApiPermissionGuard,
    ApiRateLimit, ApiRuntime, AuthMethod, ListenerManagementApiAccess, ReadApiAccess, api_routes,
    json_error_response,
};
pub use app::{TeamserverState, build_router};
pub use audit::{
    AuditDetails, AuditPage, AuditQuery, AuditRecord, AuditResultStatus, AuthVector,
    SessionActivityPage, SessionActivityQuery, SessionActivityRecord, audit_details,
    login_parameters, parameter_object, query_audit_log, query_session_activity,
    record_operator_action, record_operator_action_with_notifications,
};
pub use auth::{
    AuthError, AuthService, AuthenticationFailure, AuthenticationResult, AuthenticationSuccess,
    DEFAULT_IDLE_TIMEOUT, DEFAULT_SESSION_TTL, OperatorSession, SessionActivity,
    SessionExpiryReason, SessionPolicy, login_failure_message, login_success_message,
    session_expired_message,
};
pub use database::{
    AgentGroupRepository, AgentRepository, AgentResponseRecord, AgentResponseRepository,
    AuditLogEntry, AuditLogFilter, AuditLogPruner, AuditLogRepository,
    DEFAULT_AUDIT_PRUNE_INTERVAL_SECS, DEFAULT_AUDIT_RETENTION_DAYS, DEFAULT_BACKUP_INTERVAL_SECS,
    DEFAULT_DEGRADED_THRESHOLD, DEFAULT_PROBE_SECS, DEFAULT_QUERY_TIMEOUT_SECS,
    DEFAULT_WRITE_QUEUE_CAPACITY, Database, DatabaseBackupScheduler, DatabaseHealthMonitor,
    DatabaseHealthState, DbMasterKey, DeferredWrite, LinkRecord, LinkRepository,
    ListenerAccessRepository, ListenerRepository, ListenerStatus, LootRecord, LootRepository,
    OperatorRepository, PayloadBuildRecord, PayloadBuildRepository, PayloadBuildSummary,
    PersistedListener, PersistedListenerState, PersistedOperator, TeamserverError, WriteQueue,
};
pub use demon::{
    DemonCallbackPackage, DemonInitSecretConfig, DemonPacketParser, DemonParserError,
    ParsedDemonInit, ParsedDemonPacket, build_init_ack, build_reconnect_ack,
};
/// Default maximum bytes allowed for a single agent download.
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum bytes for a single agent↔teamserver message in either direction.
///
/// Applied as:
/// - the HTTP body limit in [`listeners`] (agent → teamserver)
/// - the WebSocket chunk size in [`websocket`] (teamserver → operator console)
///
/// Set large enough for Demon-style **uncompressed 24-bit BMP screenshots** on
/// wide multi-monitor virtual desktops (payloads can exceed 50 MiB). The former
/// 30 MiB cap caused valid screenshot callbacks to be rejected before dispatch,
/// so operators never saw matching loot rows.
pub const MAX_AGENT_MESSAGE_LEN: usize = 100 * 1024 * 1024; // 100 MiB

/// 单个 MemFile 上传分块大小：4 MiB。
///
/// 大文件上传不再一次性把整份内容塞进一个 job（会同时撑爆 HTTP 请求体、
/// teamserver 堆内存和 agent 内存），而是按这个粒度切块入队。
/// 取 4 MiB 的权衡：足够摊薄每块的协议开销，又让队列水位控制保持灵敏。
pub const UPLOAD_MEMFILE_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// 单次 GET_JOB 最多派发的 job 数。
///
/// 大文件上传会在队列里留下成百上千个 MemFile 分块。若沿用「一次 drain 全部」
/// 的行为，teamserver 会先构造一个与文件同样大的响应，直接 OOM。
/// 限制为 8 个（约 32 MiB 明文）既保证吞吐，又把单次响应控制在安全范围。
pub const MAX_JOBS_PER_DISPATCH: usize = 8;

pub use corpus_capture::CorpusCapture;
pub use dispatch::{CommandDispatchError, CommandDispatcher};
pub use events::{EventBus, EventReceiver};
pub use listeners::{
    ExternalListenerState, ListenerEventAction, ListenerManager, ListenerManagerError,
    ListenerMarkRequest, ListenerSummary, MAX_DEMON_INIT_ATTEMPTS_PER_IP, action_from_mark,
    handle_external_request, listener_config_from_operator, listener_error_event,
    listener_event_for_action, listener_removed_event, operator_requests_start,
};
pub use metrics::{MetricsHandle, MetricsInitError, install_prometheus_recorder};
pub use normalize::NormalizedMakeService;
pub use payload_builder::{
    BuildProgress, PayloadArtifact, PayloadBuildError, PayloadBuilderService, PayloadCache,
};
pub use plugins::{PluginError, PluginEvent, PluginHealthEntry, PluginRuntime};
pub use rbac::{
    AdminAccess, AuthenticatedOperator, AuthorizationError, ListenerManagementAccess, Permission,
    ReadAccess, TaskAgentAccess, authorize_agent_group_access, authorize_listener_access,
    authorize_permission, authorize_websocket_command,
};
pub use red_cell_common::crypto::hash_password_sha3;
pub use screen_stream::{
    SCREEN_FRAME_CHANNEL_CAPACITY, ScreenFrameHub, ScreenFrameSubscription, ScreenStreamStats,
};
pub use screen_udp::{
    DEFAULT_SCREEN_UDP_PORT, RegistryScreenKeys, SCREEN_UDP_MAX_TRACKED_AGENTS,
    ScreenSessionKeySource, ScreenUdpEndpoint, ScreenUdpServer, init_screen_udp_advertisement,
    screen_udp_endpoint, set_screen_udp_advertised_port,
};
pub use service::{ServiceBridge, ServiceBridgeError, service_routes};
pub use shutdown::{ActiveCallbackGuard, ShutdownController};
pub use sockets::{SocketRelayError, SocketRelayManager};
pub use webhook::AuditWebhookNotifier;
#[cfg(feature = "test-helpers")]
pub use webhook::StuckDeliveryGuard;
pub use websocket::UploadSessionStore;
pub use websocket::{
    ActiveOperatorInfo, LoginRateLimiter, OperatorConnectionManager, routes as websocket_routes,
    websocket_handler,
};
