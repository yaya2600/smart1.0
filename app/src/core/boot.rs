//! 单进程启动装配：把 profile 装配成唯一的「Core」。
//!
//! 这里是原 teamserver 「main.rs」装配序列的单进程版本：保留数据库、agent 注册表、
//! listener、payload 构建、AI 运行时、屏幕 UDP 中继与日志守卫；去掉 axum / TLS 服务端 /
//! REST 路由 / operator 连接管理 / 信号处理。调用方（master）负责在 Tokio 运行时内调用
//! 「Core::boot」，并在退出时调用「Core::shutdown」。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use red_cell_common::config::{Profile, ProfileError, ProfileValidationError};
use red_cell_common::tls::install_default_crypto_provider;
use smartlink_core::agent_liveness::spawn_agent_liveness_monitor;
use smartlink_core::agents::{AgentRegistry, DEFAULT_MAX_REGISTERED_AGENTS};
use smartlink_core::ai::run::AiRuntime;
use smartlink_core::database::backup::{DEFAULT_BACKUP_INTERVAL_SECS, DatabaseBackupScheduler};
use smartlink_core::database::health::{
    DEFAULT_DEGRADED_THRESHOLD, DEFAULT_PROBE_SECS, DEFAULT_QUERY_TIMEOUT_SECS,
    DatabaseHealthMonitor,
};
use smartlink_core::database::listeners::ListenerStatus;
use smartlink_core::database::write_queue::{DEFAULT_WRITE_QUEUE_CAPACITY, WriteQueue};
use smartlink_core::database::{Database, DbMasterKey, TeamserverError};
use smartlink_core::events::EventBus;
use smartlink_core::frame_sink::FrameSink;
use smartlink_core::logging::{LoggingInitError, init_tracing};
use smartlink_core::payload_builder::{PayloadBuildError, PayloadBuilderService};
use smartlink_core::preflight::{self, PreflightError};
use smartlink_core::screen_udp::{
    DEFAULT_SCREEN_UDP_PORT, RegistryScreenKeys, ScreenUdpServer, init_screen_udp_advertisement,
    set_screen_udp_advertised_port,
};
use smartlink_core::sockets::SocketRelayManager;
use smartlink_edge::listeners::{ListenerManager, ListenerManagerError};
use tracing::{info, warn};

use super::Core;

/// 未显式指定时使用的 profile 路径（相对进程工作目录）。
pub const DEFAULT_PROFILE_PATH: &str = "profiles/havoc.yaotl";

/// 由 profile 推导 SQLite 路径时使用的扩展名。
const DEFAULT_DATABASE_EXTENSION: &str = "sqlite";

/// 数据库主密钥文件的文件名后缀：与数据库同目录、同名前缀。
const MASTER_KEY_FILE_SUFFIX: &str = ".key";

/// 主密钥文件的固定长度（字节）。
///
/// AES-256 需要 32 字节密钥；长度不匹配即视为文件损坏或被篡改。
const MASTER_KEY_FILE_LEN: usize = 32;

/// Unix 主密钥文件的目标权限：仅所有者可读写。
#[cfg(unix)]
const MASTER_KEY_FILE_MODE: u32 = 0o600;

/// 未配置时等待回调排空的默认时长（秒）。
const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 30;

/// 单次 agent 下载的默认上限（字节）：512 MiB。
const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// 屏幕流 UDP 中继重启的最小退避间隔。
const SCREEN_UDP_RESTART_BACKOFF_MIN: Duration = Duration::from_secs(2);

/// 屏幕流 UDP 中继重启的退避上限：端口长期被占用时既不放弃恢复，也不刷爆日志。
const SCREEN_UDP_RESTART_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// 判定「一次运行足够稳定」的连续在线时长；超过后故障按偶发处理，退避归零重启。
const SCREEN_UDP_RESTART_STABLE_UPTIME: Duration = Duration::from_secs(60);

/// 屏幕流 UDP 重启退避的翻倍因子。
const SCREEN_UDP_BACKOFF_MULTIPLIER: u32 = 2;

/// 屏幕流 UDP 绑定地址的环境变量名，取值形如 「0.0.0.0:2601」。
const SCREEN_UDP_BIND_ENV: &str = "SCREEN_UDP_BIND";

/// 屏幕流 UDP 对外公告主机的环境变量名；空值等同于未设置。
const SCREEN_UDP_ADVERTISE_HOST_ENV: &str = "SCREEN_UDP_ADVERTISE_HOST";

/// 屏幕流 UDP 默认绑定 IP（全部网卡）。
const SCREEN_UDP_DEFAULT_IP: [u8; 4] = [0, 0, 0, 0];

/// 启动参数：只保留单进程运行真正需要的四项。
#[derive(Debug, Clone)]
pub struct BootOptions {
    /// YAOTL profile 路径；必填。
    pub profile_path: PathBuf,
    /// 显式指定的 SQLite 路径；为空时按 profile 路径换扩展名推导。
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
            profile_path: PathBuf::from(DEFAULT_PROFILE_PATH),
            database_path: None,
            debug: false,
            screen_udp_bind: None,
            screen_udp_advertise_host: None,
        }
    }
}

impl BootOptions {
    /// 以指定 profile 路径构造默认选项。
    #[must_use]
    pub fn new(profile_path: impl Into<PathBuf>) -> Self {
        Self { profile_path: profile_path.into(), ..Self::default() }
    }
}

/// 启动失败原因。
///
/// 每个变体都保留底层错误源，方便 UI 直接展示「哪一步坏了」，
/// 而不是只给一句「启动失败」。
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// profile 文件读取或 HCL 解析失败。
    #[error("读取 profile 失败: {0}")]
    Profile(#[from] ProfileError),
    /// profile 语义校验失败（端口冲突、字段缺失、互斥项同时设置等）。
    #[error("profile 校验失败: {0}")]
    ProfileInvalid(#[from] ProfileValidationError),
    /// 日志子系统初始化失败（目录不可写、全局 subscriber 已存在等）。
    #[error("初始化日志失败: {0}")]
    Logging(#[from] LoggingInitError),
    /// 主密钥文件读取/创建/长度校验失败。
    #[error("数据库主密钥处理失败（{path}）: {message}")]
    MasterKey {
        /// 出问题的密钥文件路径。
        path: String,
        /// 具体原因（权限不对、长度不对、RNG 不可用等）。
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
    let profile_path = options.profile_path.clone();
    let profile = Profile::from_file(&profile_path)?;
    profile.validate()?;
    let logging = init_tracing(Some(&profile), options.debug)?;

    if profile.demon.allow_legacy_ctr {
        warn!(
            "DEPRECATION WARNING: AllowLegacyCtr = true is set in your profile. \
             Legacy CTR mode resets the AES-CTR keystream to block offset 0 for every \
             packet, creating a two-time-pad vulnerability (P1 ⊕ P2 = C1 ⊕ C2). \
             Support for AllowLegacyCtr will be REMOVED on 2027-01-01. \
             Migrate Demon/Archon agents to Specter (Windows) or Phantom (Linux) before \
             that date — recompile with the new stager pointing to the same listener URL. \
             See docs/refactor/PLAN-V2-COMPLETE.md §0 for the crypto profile."
        );
    }

    let database_path = resolve_database_path(&profile_path, options.database_path.as_ref());
    let master_key = load_or_create_master_key(&database_path)?;

    preflight::run(&profile, &master_key, &database_path)?;

    let database = Database::connect_with_master_key(&database_path, master_key)
        .await
        .map_err(BootError::Database)?;

    let mut agents = AgentRegistry::load_with_max_registered_agents(
        database.clone(),
        profile.teamserver.max_registered_agents.unwrap_or(DEFAULT_MAX_REGISTERED_AGENTS),
    )
    .await
    .map_err(BootError::AgentRegistry)?;

    let bus = EventBus::default();

    // 降级写入队列：数据库熔断打开时业务写入先进队列，恢复后自动回放。
    let write_queue_capacity = profile
        .teamserver
        .database
        .as_ref()
        .and_then(|config| config.write_queue_capacity)
        .unwrap_or(DEFAULT_WRITE_QUEUE_CAPACITY);
    let write_queue = WriteQueue::new(write_queue_capacity);

    let db_health = {
        let db_config = profile.teamserver.database.as_ref();
        let timeout = Duration::from_secs(
            db_config
                .and_then(|config| config.query_timeout_secs)
                .unwrap_or(DEFAULT_QUERY_TIMEOUT_SECS),
        );
        let threshold = db_config
            .and_then(|config| config.degraded_threshold)
            .unwrap_or(DEFAULT_DEGRADED_THRESHOLD);
        let probe_interval = Duration::from_secs(
            db_config.and_then(|config| config.probe_secs).unwrap_or(DEFAULT_PROBE_SECS),
        );
        info!(?timeout, threshold, ?probe_interval, "启动数据库健康监控");
        DatabaseHealthMonitor::spawn_with_write_queue(
            database.clone(),
            bus.clone(),
            timeout,
            threshold,
            probe_interval,
            Some(write_queue.clone()),
        )
    };

    agents.set_degraded_mode_support(db_health.health_state().clone(), write_queue);
    agents.apply_replay_lockout_config(
        profile.teamserver.replay_lockout_threshold,
        profile.teamserver.replay_lockout_duration_secs,
    );

    let db_backup: Option<DatabaseBackupScheduler> = {
        let db_config = profile.teamserver.database.as_ref();
        if let Some(dir) = db_config.and_then(|config| config.backup_dir.as_deref()) {
            let backup_dir = PathBuf::from(dir);
            let interval = Duration::from_secs(
                db_config
                    .and_then(|config| config.backup_interval_secs)
                    .unwrap_or(DEFAULT_BACKUP_INTERVAL_SECS),
            );
            info!(dir = %backup_dir.display(), ?interval, "启动数据库备份调度器");
            Some(DatabaseBackupScheduler::spawn(database.clone(), backup_dir, interval))
        } else {
            None
        }
    };

    let sockets = SocketRelayManager::new(agents.clone(), bus.clone());
    let base_listeners = ListenerManager::with_max_download_bytes(
        database.clone(),
        agents.clone(),
        bus.clone(),
        sockets.clone(),
        profile.teamserver.max_download_bytes.unwrap_or(DEFAULT_MAX_DOWNLOAD_BYTES),
    );

    // InitSecrets（带版本、支持轮换）优先于已废弃的单个 InitSecret；
    // 两者同时设置会被 profile 校验拒绝。
    let mut listeners = if !profile.demon.init_secrets.is_empty() {
        let versioned: Vec<(u8, Vec<u8>)> = profile
            .demon
            .init_secrets
            .iter()
            .map(|entry| (entry.version, entry.secret.as_bytes().to_vec()))
            .collect();
        base_listeners.with_demon_init_secrets(versioned)
    } else {
        base_listeners.with_demon_init_secret(
            profile.demon.init_secret.as_deref().map(|secret| secret.as_bytes().to_vec()),
        )
    }
    .with_demon_allow_legacy_ctr(profile.demon.allow_legacy_ctr);

    if let Some(limit) = profile.teamserver.max_concurrent_downloads_per_agent {
        listeners = listeners.with_max_concurrent_downloads_per_agent(limit);
    }
    if let Some(limit) = profile.teamserver.max_aggregate_download_bytes {
        listeners = listeners.with_max_aggregate_download_bytes(limit);
    }
    if let Some(depth) = profile.teamserver.max_pivot_chain_depth {
        listeners = listeners.with_max_pivot_chain_depth(depth);
    }

    // Demon payload 工具链（MinGW + NASM）是可选依赖：没装工具链的机器
    // 仍可正常跑 listener 和会话，只是 payload 生成返回「工具链不可用」。
    let payloads = match PayloadBuilderService::from_profile(&profile) {
        Ok(builder) => builder,
        Err(PayloadBuildError::ToolchainUnavailable { message }) => {
            warn!(
                error = %message,
                "Demon payload 构建工具链不可用——payload 生成已禁用；listener 与会话操作不受影响"
            );
            PayloadBuilderService::unavailable(message)
        }
        Err(error) => return Err(BootError::Payload(error)),
    };

    let shutdown = listeners.shutdown_controller();

    listeners.sync_profile(&profile).await?;
    listeners.restore_running().await?;
    start_new_profile_listeners(&listeners, &profile).await?;

    install_default_crypto_provider();

    let liveness =
        spawn_agent_liveness_monitor(agents.clone(), sockets.clone(), bus.clone(), &profile);

    let ai = AiRuntime::from_profile(&profile).map_err(BootError::Ai)?.with_database(&database);

    // 屏幕流 UDP：agent 推流与 NACK/IDR 反馈走独立 socket，
    // 与 HTTP listener 分离，避免大帧抢占控制消息的带宽预算。
    {
        let screen_keys = RegistryScreenKeys::new(database.clone(), agents.clone());
        let screen_shutdown = shutdown.clone();
        let screen_addr = resolve_screen_udp_bind(options.screen_udp_bind.as_deref());
        let advertise_host =
            resolve_screen_udp_advertise_host(options.screen_udp_advertise_host.as_deref());
        // 先按配置登记公告；绑定成功后若端口是 0，再用系统分配的真实端口覆盖。
        init_screen_udp_advertisement(screen_addr.port(), advertise_host);
        tokio::spawn(async move {
            let mut restart_backoff = SCREEN_UDP_RESTART_BACKOFF_MIN;
            while !screen_shutdown.is_shutting_down() {
                let session_started = std::time::Instant::now();
                match ScreenUdpServer::bind(
                    screen_addr,
                    screen_keys.clone(),
                    screen_shutdown.clone(),
                )
                .await
                {
                    Ok(server) => {
                        match server.local_addr() {
                            Ok(local) => set_screen_udp_advertised_port(local.port()),
                            Err(error) => {
                                warn!(%error, "屏幕 UDP 已绑定但无法读取本地端口");
                            }
                        }
                        if let Err(error) = server.run().await {
                            warn!(%error, "屏幕 UDP 服务因错误退出");
                        }
                    }
                    Err(error) => {
                        warn!(%error, %screen_addr, "屏幕 UDP 绑定失败");
                    }
                }
                if screen_shutdown.is_shutting_down() {
                    break;
                }
                // 稳定运行过一段时间后再出事（例如对端重启）属于偶发故障，
                // 退避从头开始；连续失败则保持翻倍，避免空转刷日志。
                if session_started.elapsed() >= SCREEN_UDP_RESTART_STABLE_UPTIME {
                    restart_backoff = SCREEN_UDP_RESTART_BACKOFF_MIN;
                }
                warn!(retry_in_ms = restart_backoff.as_millis(), "屏幕 UDP 服务将在退避后重启");
                tokio::time::sleep(restart_backoff).await;
                restart_backoff = (restart_backoff * SCREEN_UDP_BACKOFF_MULTIPLIER)
                    .min(SCREEN_UDP_RESTART_BACKOFF_MAX);
            }
        });
    }

    let drain_timeout = Duration::from_secs(
        profile.teamserver.drain_timeout_secs.unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS),
    );

    info!(
        profile = %profile_path.display(),
        database = %database_path.display(),
        drain_timeout_secs = drain_timeout.as_secs(),
        "SmartLink 单进程核心已启动（无 HTTP 控制面，无 operator 登录）"
    );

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
        _liveness: liveness,
        _db_health: db_health,
        _db_backup: db_backup,
        _logging: logging,
    })
}

/// 解析数据库文件路径：显式配置优先，否则把 profile 路径的扩展名换成 sqlite。
fn resolve_database_path(profile: &Path, configured: Option<&PathBuf>) -> PathBuf {
    configured.cloned().unwrap_or_else(|| {
        let mut path = profile.to_path_buf();
        path.set_extension(DEFAULT_DATABASE_EXTENSION);
        path
    })
}

/// 由数据库路径推导主密钥文件路径：同目录、同文件名前缀、追加 .key。
fn master_key_path(database_path: &Path) -> PathBuf {
    let mut key_path = database_path.to_path_buf();
    let file_name = database_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    key_path.set_file_name(format!("{file_name}{MASTER_KEY_FILE_SUFFIX}"));
    key_path
}

/// 读取主密钥；文件不存在时生成一把新密钥并落盘。
///
/// 密钥文件固定 32 字节、Unix 下权限 0600，且必须与 SQLite 文件分离：
/// 单独泄露 .sqlite 不足以解密 agent 会话密钥。
fn load_or_create_master_key(database_path: &Path) -> Result<DbMasterKey, BootError> {
    use std::fs;
    use std::io::{Read, Write};

    let key_path = master_key_path(database_path);
    let path_display = key_path.display().to_string();

    if key_path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = fs::metadata(&key_path).map_err(|error| BootError::MasterKey {
                path: path_display.clone(),
                message: format!("无法读取密钥文件属性: {error}"),
            })?;
            let mode = metadata.permissions().mode() & 0o777;
            if mode != MASTER_KEY_FILE_MODE {
                return Err(BootError::MasterKey {
                    path: path_display.clone(),
                    message: format!(
                        "文件权限为 {mode:#05o}，要求 0600；请执行: chmod 600 {path_display}"
                    ),
                });
            }
        }

        let mut file = fs::File::open(&key_path).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法打开密钥文件: {error}"),
        })?;
        let mut raw = zeroize::Zeroizing::new([0u8; MASTER_KEY_FILE_LEN]);
        file.read_exact(raw.as_mut()).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("密钥文件必须恰好 {MASTER_KEY_FILE_LEN} 字节，可能已损坏: {error}"),
        })?;

        // 多读 1 字节：能读出内容说明文件比约定更长，视为损坏或被篡改。
        let mut extra = [0u8; 1];
        if file.read(&mut extra).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("读取密钥文件尾部失败: {error}"),
        })? != 0
        {
            return Err(BootError::MasterKey {
                path: path_display.clone(),
                message: "密钥文件超过 32 字节，可能已损坏或被篡改".to_owned(),
            });
        }

        info!(path = %path_display, "已从密钥文件加载数据库主密钥");
        Ok(DbMasterKey::from_bytes(*raw))
    } else {
        let key = DbMasterKey::random().map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法生成数据库主密钥（OS RNG 不可用）: {error}"),
        })?;

        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(MASTER_KEY_FILE_MODE)
                .open(&key_path)
                .map_err(|error| BootError::MasterKey {
                    path: path_display.clone(),
                    message: format!("无法创建密钥文件: {error}"),
                })?
        };
        #[cfg(not(unix))]
        let mut file = fs::File::create_new(&key_path).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法创建密钥文件: {error}"),
        })?;

        file.write_all(key.as_bytes()).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法写入密钥文件: {error}"),
        })?;
        info!(path = %path_display, "已生成新的数据库主密钥——请妥善保管该文件");
        Ok(key)
    }
}

/// 屏幕流 UDP 绑定地址的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScreenUdpBindOutcome {
    /// 最终采用的绑定地址。
    addr: SocketAddr,
    /// 是否因输入非法而回退到默认地址（供调用方决定打不打 warn）。
    used_fallback: bool,
}

/// 构造默认绑定地址：全部网卡 + 默认端口。
fn default_screen_udp_bind() -> SocketAddr {
    SocketAddr::from((SCREEN_UDP_DEFAULT_IP, DEFAULT_SCREEN_UDP_PORT))
}

/// 解析 「IP:PORT」 形式的屏幕流 UDP 绑定地址。
///
/// 纯函数：不读环境变量、不打日志，只报告结果与是否发生回退，
/// 便于单元测试覆盖「未设置 / 合法 / 非法 / 空串」四条分支。
fn parse_screen_udp_bind(raw: Option<&str>) -> ScreenUdpBindOutcome {
    let default_addr = default_screen_udp_bind();
    match raw.map(str::trim) {
        None => ScreenUdpBindOutcome { addr: default_addr, used_fallback: false },
        Some(value) => match value.parse::<SocketAddr>() {
            Ok(addr) => ScreenUdpBindOutcome { addr, used_fallback: false },
            Err(_) => ScreenUdpBindOutcome { addr: default_addr, used_fallback: true },
        },
    }
}

/// 解析最终使用的屏幕流 UDP 绑定地址。
///
/// 优先级：显式参数 > 环境变量 SCREEN_UDP_BIND > 默认全部网卡 + 默认端口。
/// 非法值只记 warn 并回退默认，绝不 panic、也不让启动失败。
fn resolve_screen_udp_bind(explicit: Option<&str>) -> SocketAddr {
    let env_value = std::env::var(SCREEN_UDP_BIND_ENV).ok();
    let raw = explicit.or(env_value.as_deref());
    let outcome = parse_screen_udp_bind(raw);
    if outcome.used_fallback {
        warn!(
            value = %raw.unwrap_or_default(),
            default = %outcome.addr,
            "屏幕 UDP 绑定地址非法，已回退默认值"
        );
    }
    outcome.addr
}

/// 解析最终使用的屏幕流 UDP 公告主机。
///
/// 优先级：显式参数 > 环境变量 SCREEN_UDP_ADVERTISE_HOST > 空串。
/// 空串表示 UI 复用当前连接主机名。
fn resolve_screen_udp_advertise_host(explicit: Option<&str>) -> String {
    let env_value = std::env::var(SCREEN_UDP_ADVERTISE_HOST_ENV).ok();
    match explicit.or(env_value.as_deref()).map(str::trim) {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => String::new(),
    }
}

/// 启动 profile 里新登记、但数据库状态仍是 Created 的 listener。
///
/// 已经运行（ListenerAlreadyRunning）视为成功：恢复流程与并发启动都可能撞上它。
async fn start_new_profile_listeners(
    listeners: &ListenerManager,
    profile: &Profile,
) -> Result<(), ListenerManagerError> {
    let profile_listener_names = profile_listener_names(profile);
    let summaries = listeners.list().await?;
    let new_profile_listeners: Vec<_> = summaries
        .into_iter()
        .filter(|summary| {
            summary.state.status == ListenerStatus::Created
                && profile_listener_names.iter().any(|name| name == &summary.name)
        })
        .collect();

    for listener in new_profile_listeners {
        match listeners.start(listener.name.as_str()).await {
            Ok(_) | Err(ListenerManagerError::ListenerAlreadyRunning { .. }) => {}
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

/// 收集 profile 里声明的全部 listener 名称（当前只有 HTTP 一类）。
fn profile_listener_names(profile: &Profile) -> Vec<String> {
    profile.listeners.http.iter().map(|listener| listener.name.clone()).collect()
}

#[cfg(test)]
mod tests {
    //! 纯函数级回归：路径推导与屏幕 UDP 绑定地址解析。

    use std::path::{Path, PathBuf};

    use super::{
        DEFAULT_SCREEN_UDP_PORT, master_key_path, parse_screen_udp_bind, resolve_database_path,
    };

    /// 未设置绑定地址时使用默认值，且不标记回退。
    #[test]
    fn parse_screen_udp_bind_defaults_when_absent() {
        let outcome = parse_screen_udp_bind(None);
        assert_eq!(outcome.addr.port(), DEFAULT_SCREEN_UDP_PORT);
        assert!(!outcome.used_fallback);
    }

    /// 合法地址被原样采纳。
    #[test]
    fn parse_screen_udp_bind_accepts_valid_address() {
        let outcome = parse_screen_udp_bind(Some("127.0.0.1:2601"));
        assert_eq!(outcome.addr.to_string(), "127.0.0.1:2601");
        assert!(!outcome.used_fallback);
    }

    /// 非法地址回退默认值并标记回退。
    #[test]
    fn parse_screen_udp_bind_falls_back_on_invalid_address() {
        let outcome = parse_screen_udp_bind(Some("not-an-address"));
        assert_eq!(outcome.addr.port(), DEFAULT_SCREEN_UDP_PORT);
        assert!(outcome.used_fallback);
    }

    /// 空串同样按非法处理。
    #[test]
    fn parse_screen_udp_bind_falls_back_on_empty_string() {
        let outcome = parse_screen_udp_bind(Some(""));
        assert_eq!(outcome.addr.port(), DEFAULT_SCREEN_UDP_PORT);
        assert!(outcome.used_fallback);
    }

    /// 主密钥文件与数据库同目录、同文件名前缀，后缀为 .key。
    #[test]
    fn master_key_path_appends_key_suffix() {
        let key_path = master_key_path(Path::new("/tmp/red-cell.sqlite"));
        assert_eq!(key_path, PathBuf::from("/tmp/red-cell.sqlite.key"));
    }

    /// 未显式指定数据库路径时，把 profile 扩展名换成 sqlite。
    #[test]
    fn resolve_database_path_replaces_extension() {
        let path = resolve_database_path(Path::new("/tmp/havoc.yaotl"), None);
        assert_eq!(path, PathBuf::from("/tmp/havoc.sqlite"));
    }

    /// 显式指定的数据库路径优先于推导值。
    #[test]
    fn resolve_database_path_prefers_configured_value() {
        let configured = PathBuf::from("/data/custom.db");
        let path = resolve_database_path(Path::new("/tmp/havoc.yaotl"), Some(&configured));
        assert_eq!(path, configured);
    }
}
