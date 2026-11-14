//! `Core`：单进程运行时的唯一状态容器。
//!
//! 所有业务组件在这里被一次性持有：数据库、agent 注册表、listener 管理器、
//! 屏幕帧汇聚、AI 运行时、payload 构建器与关机协调器。master 只拿到
//! `Arc<Core>`，不再持有任何 HTTP 客户端，也不存在第二份状态副本。

mod boot;
mod dispatch;

pub use boot::{BootError, BootOptions};

use std::sync::Arc;
use std::time::Duration;

use red_cell_common::config::Profile;
use smartlink_core::agent_liveness::AgentLivenessMonitor;
use smartlink_core::agents::AgentRegistry;
use smartlink_core::ai::run::AiRuntime;
use smartlink_core::database::Database;
use smartlink_core::database::backup::DatabaseBackupScheduler;
use smartlink_core::database::health::DatabaseHealthMonitor;
use smartlink_core::events::EventBus;
use smartlink_core::frame_sink::FrameSink;
use smartlink_core::logging::LoggingGuard;
use smartlink_core::payload_builder::PayloadBuilderService;
use smartlink_core::shutdown::ShutdownController;
use smartlink_core::sockets::SocketRelayManager;
use smartlink_core::upload_session::UploadSessionStore;
use smartlink_edge::listeners::ListenerManager;
use tracing::warn;

/// 单进程运行时的全部可变状态。
///
/// 字段全部在 [`Core::boot`] 中一次性装配完成；运行期只通过共享引用读写，
/// 不存在跨进程握手或状态同步。
pub struct Core {
    /// 已校验的 profile。运行期只读。
    pub cfg: Arc<Profile>,
    /// SQLite 数据库句柄（连接池克隆，内部引用计数）。
    pub db: Database,
    /// 进程内事件总线，UI 通过订阅它接收 agent 与 listener 事件。
    pub bus: EventBus,
    /// 内存中的 agent 注册表，负责 job 队列与生命周期。
    pub agents: AgentRegistry,
    /// Socket 中继（pivot / relay 链路）。
    pub sockets: SocketRelayManager,
    /// HTTP(S) listener 管理器，Demon 协议的入口。
    pub listeners: ListenerManager,
    /// 全局唯一屏幕帧槽（`FrameSink::global()`）。
    ///
    /// UDP 中继固定写入这个全局实例；UI 必须拿同一份引用才看得到帧。
    pub screen: &'static FrameSink,
    /// AI 运行时（provider、run 状态机、工具调用、记忆与知识库）。
    pub ai: AiRuntime,
    /// Demon payload 构建服务；工具链缺失时以降级状态存在。
    pub payloads: PayloadBuilderService,
    /// 关机协调器，listener 与回调共用同一个实例。
    pub shutdown: ShutdownController,
    /// 进程启动时刻，用于 `status` 返回运行时长。
    pub started_at: std::time::Instant,
    /// 启动时使用的 profile 路径（原样字符串，供 `profile` 命令回显）。
    pub profile_path: String,
    /// 关机时等待回调排空的最长时间。
    pub drain_timeout: Duration,
    /// 流式上传会话表：分块接收、入队与取消都在进程内完成。
    pub uploads: UploadSessionStore,
    /// agent 心跳存活监控。Drop 时自动 abort 后台任务，必须由 Core 持有。
    pub(crate) _liveness: AgentLivenessMonitor,
    /// 数据库健康监控（熔断与降级写入）。Drop 时自动停止。
    pub(crate) _db_health: DatabaseHealthMonitor,
    /// 定期备份调度器；未配置备份目录时为 `None`。
    pub(crate) _db_backup: Option<DatabaseBackupScheduler>,
    /// 日志后台刷盘守卫。必须活到进程退出，否则尾部日志会丢失。
    pub(crate) _logging: LoggingGuard,
}

impl Core {
    /// 按给定选项完成全部装配。
    ///
    /// 调用方必须在 Tokio 运行时内调用：AI 运行时会注册后台任务，
    /// 屏幕 UDP 中继也会在当前 runtime 上 spawn。
    pub async fn boot(options: BootOptions) -> Result<Self, BootError> {
        boot::boot(options).await
    }

    /// 优雅关机：先停 listener 并等待回调排空，再关闭数据库连接池。
    pub async fn shutdown(&self) {
        let drained = self.listeners.shutdown(self.drain_timeout).await;
        if !drained {
            warn!(
                timeout_secs = self.drain_timeout.as_secs(),
                "关机等待回调排空超时，仍有回调未完成"
            );
        }
        self.db.close().await;
    }
}
