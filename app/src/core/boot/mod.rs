//! 单进程启动装配：把内置配置装配成唯一的「Core」。
//!
//! 这里是原 teamserver 「main.rs」装配序列的单进程版本：保留数据库、agent 注册表、
//! listener、payload 构建、AI 运行时、屏幕 UDP 中继与日志守卫；去掉 axum / TLS 服务端 /
//! REST 路由 / operator 连接管理 / 信号处理。调用方（master）负责在 Tokio 运行时内调用
//! 「Core::boot」，并在退出时调用「Core::shutdown」。
//!
//! 本模块只保留公开类型与装配编排，具体步骤按职责拆到同级子模块：
//! - `config`：内置配置校验与日志初始化；
//! - `paths`：数据库路径推导与主密钥文件；
//! - `database`：SQLite 连接、健康监控与备份调度；
//! - `runtime`：agent 注册表、listener 管理器与 payload 构建服务；
//! - `screen`：屏幕流 UDP 中继的启动与退避重启；
//! - `listeners`：把数据库里尚未启动的 listener 拉起来。

mod config;
mod database;
mod listeners;
mod paths;
mod runtime;
mod screen;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use red_cell_common::config::{AiConfig, Profile, ProfileValidationError};
use red_cell_common::tls::install_default_crypto_provider;
use smartlink_core::agent_liveness::spawn_agent_liveness_monitor;
use smartlink_core::ai::run::AiRuntime;
use smartlink_core::database::{Database, TeamserverError};
use smartlink_core::events::EventBus;
use smartlink_core::frame_sink::FrameSink;
use smartlink_core::logging::LoggingInitError;
use smartlink_core::payload_builder::PayloadBuildError;
use smartlink_core::preflight::PreflightError;
use smartlink_core::sockets::SocketRelayManager;
use smartlink_core::upload_session::UploadSessionStore;
use smartlink_edge::listeners::ListenerManagerError;
use tracing::info;

use super::Core;

/// 未显式指定时使用的数据目录（相对进程工作目录）。
const DEFAULT_DATA_DIR: &str = "data";

/// 未配置时等待回调排空的默认时长（秒）。
const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 30;

/// 启动参数：只保留单进程运行真正需要的项。
#[derive(Debug, Clone)]
pub struct BootOptions {
    /// 数据目录：数据库、日志、抓取文件都落在它下面。
    ///
    /// 用相对路径（默认 `data`），双击 exe 与命令行启动都相对进程工作目录解析，
    /// 保证同一份安装只有一处数据。
    pub data_dir: PathBuf,
    /// 显式指定的 SQLite 路径；为空时落在数据目录下的固定文件名。
    pub database_path: Option<PathBuf>,
    /// 是否开启 debug 级别日志（跳过 JSON，输出可读格式）。
    pub debug: bool,
    /// 屏幕流 UDP 绑定地址覆盖值，形如 「0.0.0.0:2601」。
    pub screen_udp_bind: Option<String>,
    /// 屏幕流 UDP 对外公告主机覆盖值；空串表示复用当前连接主机名。
    pub screen_udp_advertise_host: Option<String>,
}

impl Default for BootOptions {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from(DEFAULT_DATA_DIR),
            database_path: None,
            debug: false,
            screen_udp_bind: None,
            screen_udp_advertise_host: None,
        }
    }
}

/// 启动失败原因。
///
/// 每个变体都保留底层错误源，方便 UI 直接展示「哪一步坏了」，
/// 而不是只给一句「启动失败」。
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// profile 语义校验失败（端口冲突、字段缺失、互斥项同时设置等）。
    #[error("profile 校验失败: {0}")]
    ProfileInvalid(#[from] ProfileValidationError),
    /// 日志子系统初始化失败（目录不可写、全局 subscriber 已存在等）。
    #[error("初始化日志失败: {0}")]
    Logging(#[from] LoggingInitError),
    /// 主密钥处理失败：旧版密钥文件读取、数据库存取或长度校验出错。
    #[error("数据库主密钥处理失败（{path}）: {message}")]
    MasterKey {
        /// 涉及的密钥来源路径（旧版 `.key` 文件或数据库文件）。
        path: String,
        /// 具体原因（权限不对、长度不对、RNG 不可用等）。
        message: String,
    },
    /// 数据目录创建失败（没有写权限、同名文件挡路等）。
    #[error("创建数据目录失败（{path}）: {message}")]
    DataDir {
        /// 目标目录。
        path: String,
        /// 具体原因。
        message: String,
    },
    /// 启动前环境自检失败（磁盘空间、目录权限、残留锁文件等）。
    #[error("启动前自检失败: {0}")]
    Preflight(#[from] PreflightError),
    /// 打开 SQLite 数据库失败。
    #[error("打开数据库失败: {0}")]
    Database(#[source] TeamserverError),
    /// 加载 agent 注册表失败。
    #[error("加载 agent 注册表失败: {0}")]
    AgentRegistry(#[source] TeamserverError),
    /// listener 同步/恢复/启动失败。
    #[error("listener 初始化失败: {0}")]
    Listener(#[from] ListenerManagerError),
    /// payload 构建服务校验失败（工具链缺失时不算失败，只降级）。
    #[error("payload 构建服务初始化失败: {0}")]
    Payload(#[source] PayloadBuildError),
    /// AI 运行时初始化失败（provider 配置非法、OS RNG 不可用等）。
    #[error("AI 运行时初始化失败: {0}")]
    Ai(#[source] TeamserverError),
}

/// 完成全部装配并返回可用的核心状态。
///
/// 必须在 Tokio 运行时内调用：数据库、listener、AI 与屏幕 UDP 中继都会
/// 在当前 runtime 上 spawn 后台任务。
pub(super) async fn boot(options: BootOptions) -> Result<Core, BootError> {
    // 第一步：内置配置 → 日志。日志必须先起来，后面每一步的告警才留得下现场。
    let loaded = config::load(&options)?;
    let mut profile = loaded.profile;
    let logging = loaded.logging;

    // 数据目录不存在就先建出来：数据库、日志、抓取文件都依赖它。
    std::fs::create_dir_all(&options.data_dir).map_err(|error| BootError::DataDir {
        path: options.data_dir.display().to_string(),
        message: error.to_string(),
    })?;

    // 第二步：推导数据库路径、解析（或初始化）主密钥、跑自检并打开 SQLite。
    // 主密钥按用户要求明文存在数据库内，旧版 `<db>.key` 会在这一步迁移退役。
    let database_path =
        paths::resolve_database_path(&options.data_dir, options.database_path.as_ref());
    let database = database::open(&profile, &database_path).await?;

    // 设置表里的 AI 供应商与预算覆盖 profile 的同名字段：供应商只动
    // providers / default_provider，预算四项（档位、上下文窗口、单轮 token、
    // 单轮费用）各写各的，两者互不依赖。密钥同时取出，稍后交给 AI 运行时
    // 按“供应商 ID → 明文”使用。
    let ai_secrets = apply_saved_ai_settings(&database, &mut profile).await?;

    // 第三步：加载 agent 注册表，建立进程内事件总线。
    let mut agents = runtime::load_agents(&database, &profile).await?;
    let bus = EventBus::default();

    // 降级写入队列：数据库熔断打开时业务写入先进队列，恢复后自动回放。
    let (write_queue, db_health) = database::start_health_monitor(&profile, &database, &bus);
    agents.set_degraded_mode_support(db_health.health_state().clone(), write_queue);
    agents.apply_replay_lockout_config(
        profile.teamserver.replay_lockout_threshold,
        profile.teamserver.replay_lockout_duration_secs,
    );

    let db_backup = database::start_backup_scheduler(&profile, &database);

    // 第四步：socket 中继 → listener 管理器 → payload 构建服务。
    let sockets = SocketRelayManager::new(agents.clone(), bus.clone());
    let listeners = runtime::build_listeners(&profile, &database, &agents, &bus, &sockets);

    // Demon payload 工具链（MinGW + NASM）是可选依赖：没装工具链的机器
    // 仍可正常跑 listener 和会话，只是 payload 生成返回「工具链不可用」。
    let payloads = runtime::build_payloads(&profile)?;

    let shutdown = listeners.shutdown_controller();

    // 第五步：先为历史缺证书的 HTTPS listener 补签持久化自签证书，
    // 再恢复上次运行中的 listener 并把库里尚未启动的条目拉起来。
    listeners::backfill_missing_https_certs(&listeners, &options.data_dir).await;
    listeners.restore_running().await?;
    listeners::start_created_listeners(&listeners).await?;

    install_default_crypto_provider();

    // 第六步：心跳存活监控、AI 运行时、屏幕 UDP 中继。
    let liveness =
        spawn_agent_liveness_monitor(agents.clone(), sockets.clone(), bus.clone(), &profile);

    // AI 供应商的 ApiKeyFile 允许写相对路径；这里把数据目录一并传下去，
    // 否则双击 exe（cwd = exe 目录）时相对路径会解析到错误位置。
    let ai =
        AiRuntime::from_profile_with_base_dir(&profile, Some(&options.data_dir), Some(&ai_secrets))
            .map_err(BootError::Ai)?
            .with_database(&database);

    // MCP 客户端在启动时绑定进程内共享中枢并后台刷新已配置的服务器：
    // 否则用户没打开设置页时 `McpHub::current()` 是 None，AI 看不到任何 mcp__ 工具。
    let mcp_hub = smartlink_core::ai::McpHub::global(database.pool().clone());
    {
        let hub = mcp_hub.clone();
        tokio::spawn(async move {
            match hub.refresh(None).await {
                Ok(views) => tracing::info!(servers = views.len(), "MCP 客户端启动刷新完成"),
                Err(err) => tracing::warn!(error = %err, "MCP 客户端启动刷新失败"),
            }
        });
    }
    // 屏幕流 UDP：agent 推流与 NACK/IDR 反馈走独立 socket，
    // 与 HTTP listener 分离，避免大帧抢占控制消息的带宽预算。
    // KCP 数据面复用 listener 的下载表、事件总线、agent 注册表与数据库：
    // 2515 / 2530 / 2560 / 2600 的 KCP 完整消息必须落到与 TCP 回调完全相同的
    // 落库与广播路径。
    screen::spawn_screen_udp(
        &database,
        &agents,
        &shutdown,
        options.screen_udp_bind.as_deref(),
        options.screen_udp_advertise_host.as_deref(),
        smartlink_core::screen_udp::KcpDataPlane {
            events: bus.clone(),
            downloads: listeners.downloads(),
            registry: agents.clone(),
            database: database.clone(),
        },
    );

    // 第七步：上传会话表与关机排空预算。
    let uploads = UploadSessionStore::new();
    let drain_timeout = Duration::from_secs(
        profile.teamserver.drain_timeout_secs.unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS),
    );

    info!(
        data_dir = %options.data_dir.display(),
        database = %database_path.display(),
        drain_timeout_secs = drain_timeout.as_secs(),
        "SmartLink 单进程核心已启动（无 HTTP 控制面，无 operator 登录）"
    );

    // 远程目标簿与凭据保险箱共用同一个连接池；密钥在首次读写凭据时惰性解析。
    let remote_targets = smartlink_core::remote::RemoteTargets::new(database.pool().clone());
    let remote_vault = smartlink_core::remote::RemoteVault::new(database.pool().clone());

    Ok(Core {
        cfg: Arc::new(profile),
        db: database,
        bus,
        agents,
        sockets,
        listeners,
        screen: FrameSink::global(),
        ai,
        payloads,
        shutdown,
        drain_timeout,
        uploads,
        remote: smartlink_core::remote::RemoteManager::new(),
        remote_targets,
        remote_vault,
        remote_pty: smartlink_core::remote::ssh_pty::SshPtyManager::new(),
        remote_rdp: smartlink_core::remote::RdpRegistry::new(),
        rdp_open_locks: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        remote_sftp: smartlink_core::remote::sftp::SftpManager::new(),
        started_at: std::time::Instant::now(),
        data_dir: options.data_dir.display().to_string(),
        database_path: database_path.display().to_string(),
        _liveness: liveness,
        _db_health: db_health,
        _db_backup: db_backup,
        _logging: logging,
    })
}

/// 把设置表里保存的 AI 供应商与预算合并进内存 profile，并返回“供应商 ID → 明文密钥”。
///
/// 合并规则：
/// - 预算四项（`ai.budget.*`）与供应商彼此独立：只改过预算、从没存过供应商的用户
///   也必须生效，所以预算先写回，再处理供应商；
/// - 供应商只有 `ai.providers_json` 存在时才覆盖，避免老用户的 profile 配置被空表清掉；
/// - 供应商覆盖只动 `providers` 与 `default_provider`，其余调优字段保留 profile 原值；
/// - profile 完全没有 `Ai` 块时，用 `AiConfig::from_providers` 给一份默认配置；
/// - 密钥按明文从 `ai.secret.*` 收集，返回值只交给 AI 运行时，不写日志。
async fn apply_saved_ai_settings(
    database: &Database,
    profile: &mut Profile,
) -> Result<HashMap<String, String>, BootError> {
    let settings = database.settings();

    // 预算先落：即便下面因为没有供应商而提前返回，用户改过的档位与上限也已经生效。
    // T3：遇到非法持久化值只告警并回落默认，绝不让单个坏配置锁死进程启动。
    match settings.load_ai_budget().await {
        Ok(Some(budget)) => {
            let ai = profile
                .ai
                .get_or_insert_with(|| AiConfig::from_providers(Vec::new(), String::new()));
            budget.apply_to(ai);
        }
        Ok(None) => {}
        Err(smartlink_core::database::TeamserverError::InvalidPersistedValue {
            field,
            message,
        }) => {
            tracing::warn!(%field, %message, "启动读取 AI 预算遇到非法持久化值，回落默认预算");
        }
        Err(error) => return Err(BootError::Database(error)),
    }

    let Some(providers) = settings.load_ai_providers().await.map_err(BootError::Database)? else {
        // 界面从未保存过供应商：供应商沿用 profile，连密钥也不覆盖。
        return Ok(HashMap::new());
    };
    let default_provider =
        settings.load_ai_default_provider().await.map_err(BootError::Database)?.unwrap_or_default();

    match profile.ai.as_mut() {
        Some(ai) => {
            ai.providers = providers;
            ai.default_provider = default_provider;
        }
        None => {
            profile.ai = Some(AiConfig::from_providers(providers, default_provider));
        }
    }

    settings.load_ai_secrets().await.map_err(BootError::Database)
}
