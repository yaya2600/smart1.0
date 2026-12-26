//! `Core`：单进程运行时的唯一状态容器。
//!
//! 所有业务组件在这里被一次性持有：数据库、agent 注册表、listener 管理器、
//! 屏幕帧汇聚、AI 运行时、payload 构建器与关机协调器。master 只拿到
//! `Arc<Core>`，不再持有任何 HTTP 客户端，也不存在第二份状态副本。

pub mod ai_settings;
mod boot;
mod dispatch;
pub(crate) mod listener_tls;
pub mod remote_targets;
pub mod sftp;

pub use boot::{BootError, BootOptions};

use std::collections::HashMap;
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
use smartlink_core::remote::{RemoteProtocol, RemoteSessionInfo, TERMINAL_SESSION_RETENTION_MS};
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
    /// 数据目录（原样字符串，供 `paths` 命令回显）。
    ///
    /// 数据库、日志、抓取文件都落在这里；运行期只读，用于系统信息页展示。
    pub data_dir: String,
    /// 启动时解析出的 SQLite 文件路径（原样字符串，供 `paths` 命令回显）。
    ///
    /// 默认落在数据目录下的固定文件名，也可由 `BootOptions.database_path` 覆盖。
    /// 运行期只读，用于系统信息页展示。
    pub database_path: String,
    /// 关机时等待回调排空的最长时间。
    pub drain_timeout: Duration,
    /// 流式上传会话表：分块接收、入队与取消都在进程内完成。
    pub uploads: UploadSessionStore,
    /// 远程会话元数据表（SSH/RDP 的 id、主机、状态）。
    ///
    /// 只登记公共元数据：真正的 PTY 字节流在 `remote_pty`，图形帧与输入在
    /// `remote_rdp`，三者按同一个会话 id 对齐。
    pub remote: smartlink_core::remote::RemoteManager,
    /// 远程目标簿（SSH/RDP 的配置数据，落 SQLite）。
    pub remote_targets: smartlink_core::remote::RemoteTargets,
    /// 远程凭据保险箱（密码 / 私钥的加密存储）。
    pub remote_vault: smartlink_core::remote::RemoteVault,
    /// SSH 交互式 PTY 会话表（持久终端后端）。
    ///
    /// 与一次性远程 exec 分开：这条链把连接、会话与远端 shell 都留在内存，
    /// 前端按绝对字节游标拉增量；会话 id 复用远程会话表的 id。
    pub remote_pty: smartlink_core::remote::ssh_pty::SshPtyManager,
    /// RDP 连接表：一条连接 + 一个帧泵 + 最新帧缓存，随会话关闭显式移除。
    ///
    /// 与 SSH PTY 分开：RDP 是像素流，需要自己的取帧任务与去重游标，
    /// 不会进 PTY 的字节缓冲。
    pub remote_rdp: smartlink_core::remote::RdpRegistry,
    /// RDP 同主机打开互斥表：键是归一化后的 小写主机名:端口。
    ///
    /// Windows 单会话版 RDP 不允许同一账号二次连接，否则服务端会把先连的那条
    /// 当成「另一用户登入」强行踢掉。外层锁只在取/建内层锁时短暂持有；真正的
    /// 临界区是内层 Arc<tokio::sync::Mutex<()>>，覆盖「查旧表 → 关失效 →
    /// 分配 → 建连 → 置状态」整段，并发两次打开同一主机也会串行落定。
    pub rdp_open_locks: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// SFTP 会话表：按远程会话 id 各挂一条独立 SSH 连接。
    ///
    /// 与 PTY 分开：SFTP 只承载目录浏览与分块文件读写，不共享终端通道；
    /// 会话 id 复用 `remote` 的分配结果，关闭时由命令层一并回收。
    pub remote_sftp: sftp::SftpManager,
    /// agent 心跳存活监控。Drop 时自动 abort 后台任务，必须由 Core 持有。
    pub(crate) _liveness: AgentLivenessMonitor,
    /// 数据库健康监控（熔断与降级写入）。Drop 时自动停止。
    pub(crate) _db_health: DatabaseHealthMonitor,
    /// 定期备份调度器；未配置备份目录时为 `None`。
    pub(crate) _db_backup: Option<DatabaseBackupScheduler>,
    /// 日志后台刷盘守卫。必须活到进程退出，否则尾部日志会丢失。
    pub(crate) _logging: LoggingGuard,
}

/// RDP 同主机打开锁表的软上限；超过后在取锁时清掉无人持有的空桶。
///
/// 单用户日常只会连少数几台主机，这个阈值只防止长跑进程按历史主机无限攒 Arc。
const RDP_OPEN_LOCK_TABLE_SOFT_LIMIT: usize = 64;

impl Core {
    /// 按给定选项完成全部装配。
    ///
    /// 调用方必须在 Tokio 运行时内调用：AI 运行时会注册后台任务，
    /// 屏幕 UDP 中继也会在当前 runtime 上 spawn。
    pub async fn boot(options: BootOptions) -> Result<Self, BootError> {
        boot::boot(options).await
    }

    /// 取进程内共享的 MCP 客户端中枢，避免 L5 命令层直触 `db.pool()`。
    pub fn mcp_hub(&self) -> Arc<smartlink_core::ai::McpHub> {
        smartlink_core::ai::McpHub::global(self.db.pool().clone())
    }

    /// 取远程会话快照：先对账僵尸会话，再由会话表按保留期过滤。
    ///
    /// Tauri `remote_status` 与派发层 `remote.session_list` 共用这一条路径，
    /// 避免一边对账一边不对账，前端与 AI 看到两套不同的会话集合。
    pub fn remote_session_snapshot(&self) -> Vec<RemoteSessionInfo> {
        self.remote.reconcile(|protocol, session_id| match protocol {
            RemoteProtocol::Ssh => self.remote_pty.is_alive(session_id),
            RemoteProtocol::Rdp => self.remote_rdp.is_alive(session_id),
        });
        // 元数据表只负责把死会话标 Failed；传输层的 RDP 槽位（含 Arc<RdpConnection>
        // 与最后一帧缓冲）得由注册表自己回收，否则进程长期运行会一直攒死槽位。
        // 宽限期与会话表一致，保证前端至少看到一次「已断开」。
        self.remote_rdp.sweep_dead(Duration::from_millis(TERMINAL_SESSION_RETENTION_MS));
        self.remote.list()
    }

    /// 取某台 RDP 主机的打开互斥守卫，键为归一化后的 小写主机名:端口。
    ///
    /// 返回的内层锁守卫要一直持有到会话已分配、连接已建立、状态已落定；
    /// 后到的同主机请求在守卫上排队，拿到时看到的必然是「可复用」或「已失败」，
    /// 不会两条连接同时打到同一台 Windows 上互相踢下线。
    pub async fn rdp_open_guard(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut table = self.rdp_open_locks.lock().await;
            // 只有表持有引用的桶（strong_count == 1）说明当前没人持有也没人等待，
            // 顺手回收；正在排队或已拿到守卫的桶计数大于 1，不会被误删。
            if table.len() > RDP_OPEN_LOCK_TABLE_SOFT_LIMIT {
                table.retain(|_, lock| Arc::strong_count(lock) > 1);
            }
            let lock = table
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())));
            Arc::clone(lock)
        };
        lock.lock_owned().await
    }

    /// 直读指定构建产物的原始字节（带 SHA-256 校验，不经 Base64 信封）。
    pub async fn read_payload_bytes(
        &self,
        id: &str,
    ) -> Result<Vec<u8>, smartlink_core::ai::types::ToolError> {
        dispatch::payload::read_payload_bytes(self, id).await
    }

    /// 直读指定抓取结果的原始字节（不经 Base64 信封）。
    pub async fn read_loot_bytes(
        &self,
        id: i64,
    ) -> Result<Vec<u8>, smartlink_core::ai::types::ToolError> {
        <Self as smartlink_core::ai::tools::runtime::CoreDispatch>::read_loot(self, id).await
    }

    /// 直接按原始字节把文件上传任务排进指定 agent 队列（零 Base64）。
    pub async fn upload_agent_bytes(
        &self,
        agent_id: &str,
        remote_path: &str,
        content: &[u8],
    ) -> Result<serde_json::Value, smartlink_core::ai::types::ToolError> {
        dispatch::transfer::upload_bytes(self, agent_id, remote_path, content).await
    }

    /// 取消指定 agent 队列中属于 `task_id` 的全部未派发任务（如大文件上传中途取消）。
    pub async fn cancel_agent_task(
        &self,
        agent_id: &str,
        task_id: &str,
    ) -> Result<usize, smartlink_core::ai::types::ToolError> {
        let parsed = smartlink_core::parse_agent_id(agent_id).map_err(|error| {
            smartlink_core::ai::types::ToolError::invalid(format!("agent_id 不合法：{error}"))
        })?;
        let trimmed = task_id.trim();
        if trimmed.is_empty() {
            return Err(smartlink_core::ai::types::ToolError::invalid("task_id 不能为空"));
        }
        self.agents.cancel_jobs_by_task_id(parsed, trimmed).await.map_err(|error| {
            smartlink_core::ai::types::ToolError::api("CANCEL_TASK_FAILED", error.to_string())
        })
    }

    /// 直接按原始二进制载荷把一条 agent 任务排进队列（零 Base64）。
    pub async fn enqueue_raw_agent_command(
        &self,
        agent_id: &str,
        command_id: u32,
        command_line: &str,
        payload: Vec<u8>,
    ) -> Result<serde_json::Value, smartlink_core::ai::types::ToolError> {
        dispatch::agents::enqueue_raw_command(self, agent_id, command_id, command_line, payload)
            .await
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
        // 通知 AI run 取消、中止上传泵与未结束后台任务，再关闭数据库连接池。
        self.ai.shutdown();
        self.uploads.shutdown();
        self.db.close().await;
    }
}

/// 单测装配使用的关机排空预算（秒）。
///
/// 与 `boot` 模块的默认值保持一致，测试里不需要为了这个数字去读 profile。
#[cfg(test)]
const TEST_DRAIN_TIMEOUT_SECS: u64 = 30;

/// 单测装配使用的数据目录回显值。
///
/// `paths` 命令会把它原样返回，测试按这个固定字符串断言。
#[cfg(test)]
const TEST_DATA_DIR: &str = "data";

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
        // 内置配置已带完整默认值；测试只改绑定地址，让状态断言稳定。
        let mut profile = Profile::default();
        profile.teamserver.host = "127.0.0.1".to_owned();
        profile.validate().expect("测试配置必须通过语义校验");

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

        // 两个远程仓储都只克隆连接池句柄；密钥在第一次读写凭据时才惰性解析。
        let remote_targets = smartlink_core::remote::RemoteTargets::new(db.pool().clone());
        let remote_vault = smartlink_core::remote::RemoteVault::new(db.pool().clone());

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
            remote: smartlink_core::remote::RemoteManager::new(),
            remote_targets,
            remote_vault,
            remote_pty: smartlink_core::remote::ssh_pty::SshPtyManager::new(),
            remote_rdp: smartlink_core::remote::RdpRegistry::new(),
            rdp_open_locks: tokio::sync::Mutex::new(HashMap::new()),
            remote_sftp: sftp::SftpManager::new(),
            started_at: std::time::Instant::now(),
            data_dir: TEST_DATA_DIR.to_owned(),
            database_path: TEST_DATABASE_PATH.to_owned(),
            // 两个监控器都只持有一个永不完成的占位任务，Drop 时自动 abort。
            _liveness: AgentLivenessMonitor::idle_for_test(),
            _db_health: DatabaseHealthMonitor::idle_for_test(),
            _db_backup: None,
            _logging: LoggingGuard::idle_for_test(),
        }
    }
}
