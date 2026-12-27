//! SmartLink 业务核心 crate。
//!
//! 本 crate 从原 teamserver 抽出，不含任何 HTTP/REST/WebSocket 层。
//! 业务逻辑（DB、agent 注册表、listener 管理、payload 构建、AI 运行时）直接被 master Tauri command 调用。
//!
//! 分层约定：本 crate 只允许向下依赖 `common` / `ai-core`；禁止依赖 master 或 Tauri。

// 测试允许 unwrap 断言；生产代码仍由 workspace lint 禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod agent_events;
pub mod agent_liveness;
pub mod agent_metadata;
pub mod agent_tasks;
pub mod agents;
pub use smartlink_ai as ai;
pub mod clock;
pub use smartlink_database as database;
pub mod dispatch;
pub use smartlink_events as events;
pub mod frame_sink;
pub use smartlink_image::{image_encode, image_format};
pub use smartlink_logging as logging;
pub use smartlink_payload as payload_builder;
pub mod payload_ecdh;
pub mod platform;
pub mod preflight;
pub use smartlink_remote as remote;
pub mod screen_udp;
pub mod screen_udp_kcp_dispatch;
mod screen_udp_kcp_lane;
pub use smartlink_shutdown as shutdown;
pub mod sockets;
pub mod upload_session;

pub use agent_liveness::{AgentLivenessMonitor, spawn_agent_liveness_monitor};
pub use agent_metadata::{
    DemonCallbackPackage, DemonInitSecretConfig, INIT_EXT_ARCHON_BODY_BE, INIT_EXT_MONOTONIC_CTR,
    INIT_EXT_SEQ_PROTECTED,
};
pub use agent_tasks::{
    AgentCommandError, build_jobs, build_memfile_chunk_job, build_upload_final_job,
    build_upload_jobs, execute_agent_task, handle_agent_remove, parse_agent_id,
};
pub use agents::{AgentRegistry, DEFAULT_MAX_REGISTERED_AGENTS, Job, PivotInfo, QueuedJob};
pub use ai::run::AiRuntime;
pub use clock::{next_task_id, now_rfc3339};
pub use database::backup::{DEFAULT_BACKUP_INTERVAL_SECS, DatabaseBackupScheduler};
pub use database::health::{
    DEFAULT_DEGRADED_THRESHOLD, DEFAULT_PROBE_SECS, DEFAULT_QUERY_TIMEOUT_SECS,
    DatabaseHealthMonitor,
};
pub use database::listeners::ListenerStatus;
pub use database::write_queue::{DEFAULT_WRITE_QUEUE_CAPACITY, WriteQueue};
pub use database::{
    AgentRepository, AgentResponseRecord, Database, DbMasterKey, EcdhRepository,
    ListenerRepository, LootRecord, LootRepository, TeamserverError, TransferRepository,
};
pub use events::{EventBus, EventReceiver};
pub use frame_sink::{FrameSink, FrameSinkStats, KcpDownlinkMessage, ScreenUdpMetrics};
pub use logging::{LoggingGuard, LoggingInitError, init_tracing};
pub use payload_builder::{PayloadBuildError, PayloadBuilderService};
pub use preflight::{PreflightError, run as run_preflight};
pub use screen_udp::{
    DEFAULT_SCREEN_UDP_PORT, KcpDataPlane, RegistryScreenKeys, SCREEN_UDP_MAX_TRACKED_AGENTS,
    ScreenSessionKeySource, ScreenUdpEndpoint, ScreenUdpServer, init_screen_udp_advertisement,
    screen_udp_endpoint, set_screen_udp_advertised_port,
};
pub use shutdown::{ActiveCallbackGuard, ShutdownController};
pub use sockets::SocketRelayManager;
pub use upload_session::{
    MAX_ACTIVE_UPLOAD_SESSIONS, MAX_UPLOAD_BYTES, MAX_UPLOAD_TEMP_BYTES,
    UPLOAD_QUEUE_LOW_WATERMARK, UploadPumpContext, UploadSessionError, UploadSessionSnapshot,
    UploadSessionState, UploadSessionStore, UploadSessionView, spawn_upload_pump,
};

/// 单次 agent 下载允许的最大字节数（512 MiB）。
///
/// 下载 tracker 以它为默认上限；超过即拒绝继续写入，避免磁盘被写满。
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// 单条 agent↔teamserver 消息的字节上限：100 MiB。
///
/// 同时作用于两处：
/// - HTTP listener 的请求体上限（agent → teamserver）；
/// - 操作台 WebSocket 的分块上限（teamserver → operator）。
///
/// 取值理由：Demon 风格截图是不压缩的 24 位 BMP，宽屏多显示器虚拟桌面下单张
/// 就可能超过 50 MiB；此前的 30 MiB 上限会在派发前丢掉合法截图回调，操作员
/// 因此看不到对应的 loot 记录。
pub const MAX_AGENT_MESSAGE_LEN: usize = 100 * 1024 * 1024;
/// 单次 GET_JOB 最多派发的 job 数。
///
/// 大文件上传会在队列里留下成百上千个 MemFile 分块。若沿用「一次 drain 全部」
/// 的行为，teamserver 会先构造一个与文件同样大的响应，直接 OOM。
/// 限制为 8 个（约 32 MiB 明文）既保证吞吐，又把单次响应控制在安全范围。
pub const MAX_JOBS_PER_DISPATCH: usize = 8;

/// 单个 MemFile 上传分块大小：8 MiB。
///
/// 大文件上传不一次性塞进单个 job（会同时撑爆请求体、堆内存和 agent 内存），
/// 而是按 8 MiB 切块入队（单次 8 个 job 约 64 MiB，仍在 100 MiB 消息上限内），
/// 配合 Specter 传输期 20 ms 快速轮询把上传吞吐翻倍。
pub const UPLOAD_MEMFILE_CHUNK_BYTES: usize = 8 * 1024 * 1024;
