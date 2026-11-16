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
    /// 启动时解析出的 SQLite 文件路径（原样字符串，供 `paths` 命令回显）。
    ///
    /// 与 `profile_path` 同源：默认由 profile 路径换扩展名得到，也可由
    /// `BootOptions.database_path` 覆盖。运行期只读，用于系统信息页展示。
    pub database_path: String,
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

/// 单测装配使用的关机排空预算（秒）。
///
/// 与 `boot` 模块的默认值保持一致，测试里不需要为了这个数字去读 profile。
#[cfg(test)]
const TEST_DRAIN_TIMEOUT_SECS: u64 = 30;

/// 单测装配使用的 profile 路径回显值。
///
/// `profile` 命令会把它原样返回，测试按这个固定字符串断言。
#[cfg(test)]
const TEST_PROFILE_PATH: &str = "profiles/test.yaotl";

/// 单测装配使用的数据库路径回显值。
///
/// 测试装配用的是内存库，没有真实文件；这里只钉住 `paths` 命令的回显口径。
#[cfg(test)]
const TEST_DATABASE_PATH: &str = "data/test.sqlite";

#[cfg(test)]
use smartlink_core::agents::DEFAULT_MAX_REGISTERED_AGENTS;

#[cfg(test)]
impl Core {
    /// 仅供单进程分发层测试的内存装配。
    ///
    /// 和 [`Core::boot`] 的区别只在「不起副作用」：数据库是 `:memory:`，
    /// listener 只构造不启动，屏幕 UDP、心跳监控、备份调度、日志刷盘线程
    /// 一律不拉起。这样测试可以在毫秒级拿到一个可调用的 `Core`。
    pub(crate) async fn new_for_test() -> Self {
        // 最小 profile：分发层只读 Teamserver 主机/端口与 Demon 展示字段，
        // 其余块留空，靠 `Profile` 的默认值补齐。
        let profile = Profile::parse(
            r#"
Teamserver {
    Host = "127.0.0.1"
    Port = 50000
}
Demon {}
"#,
        )
        .expect("测试 profile 必须能被 HCL 解析");
        profile.validate().expect("测试 profile 必须通过语义校验");

        // 单连接内存库：`:memory:` 的每个连接都是独立库，必须保持单连接。
        let db = Database::connect_in_memory().await.expect("内存数据库必须能打开");
        let agents = AgentRegistry::load_with_max_registered_agents(
            db.clone(),
            DEFAULT_MAX_REGISTERED_AGENTS,
        )
        .await
        .expect("空库加载 agent 注册表必须成功");

        let bus = EventBus::default();
        let sockets = SocketRelayManager::new(agents.clone(), bus.clone());
        let listeners =
            ListenerManager::new(db.clone(), agents.clone(), bus.clone(), sockets.clone());
        let shutdown = listeners.shutdown_controller();

        Self {
            cfg: Arc::new(profile),
            db,
            bus,
            agents,
            sockets,
            listeners,
            screen: FrameSink::global(),
            ai: AiRuntime::disabled(),
            payloads: PayloadBuilderService::unavailable("测试装配不构建 payload"),
            shutdown,
            drain_timeout: Duration::from_secs(TEST_DRAIN_TIMEOUT_SECS),
            uploads: UploadSessionStore::new(),
            started_at: std::time::Instant::now(),
            profile_path: TEST_PROFILE_PATH.to_owned(),
            database_path: TEST_DATABASE_PATH.to_owned(),
            // 两个监控器都只持有一个永不完成的占位任务，Drop 时自动 abort。
            _liveness: AgentLivenessMonitor::idle_for_test(),
            _db_health: DatabaseHealthMonitor::idle_for_test(),
            _db_backup: None,
            _logging: LoggingGuard::idle_for_test(),
        }
    }
}
