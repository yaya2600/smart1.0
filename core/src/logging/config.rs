use std::env;
use std::path::PathBuf;

use red_cell_common::config::{LogFormat, LogRotation, Profile};
use thiserror::Error;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

/// 日志初始化后必须持有的守卫对象。
///
/// 文件日志通过 `tracing_appender` 的后台线程异步刷盘，守卫一旦被 drop，
/// 后台线程会停止并丢失未写入的日志；因此调用方必须把它活到进程退出。
#[derive(Debug)]
pub struct LoggingGuard {
    /// 文件日志的后台刷盘守卫；仅在启用文件输出时为 `Some`。
    pub(super) _file_guard: Option<WorkerGuard>,
}

impl LoggingGuard {
    /// 构造一个不持有文件日志守卫的实例，仅供单测装配使用。
    ///
    /// 单测不落盘，也就不需要后台刷盘线程；生产路径必须走 `init()`，
    /// 那里才会设置真正的 `WorkerGuard`。
    #[doc(hidden)]
    #[must_use]
    pub fn idle_for_test() -> Self {
        Self { _file_guard: None }
    }
}

/// 从 profile 与环境变量解析出的最终日志配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedLoggingConfig {
    /// `tracing_subscriber::EnvFilter` 指令，例如 `info` 或 `smartlink_core=debug`。
    pub(super) filter_directive: String,
    /// 控制台与文件共用的输出格式。
    pub(super) format: LogFormat,
    /// 文件输出配置；`None` 表示只写控制台。
    pub(super) file: Option<ResolvedFileLoggingConfig>,
}

/// 文件日志的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedFileLoggingConfig {
    /// 日志目录绝对或相对路径。
    pub(super) directory: PathBuf,
    /// 日志文件名前缀。
    pub(super) prefix: String,
    /// 文件滚动周期。
    pub(super) rotation: LogRotation,
}

/// 日志初始化过程中可能出现的错误。
#[derive(Debug, Error)]
pub enum LoggingInitError {
    /// `RUST_LOG` 或 profile 里的过滤指令不是合法语法。
    #[error("failed to configure tracing filter `{directive}`: {message}")]
    InvalidFilter {
        /// 触发错误的原始过滤指令。
        directive: String,
        /// 底层解析器给出的错误信息。
        message: String,
    },
    /// 日志目录创建失败（权限不足、路径被普通文件占用等）。
    #[error("failed to create log directory `{path}`: {source}")]
    CreateLogDirectory {
        /// 创建失败的目录路径。
        path: PathBuf,
        /// 底层 IO 错误。
        source: std::io::Error,
    },
    /// 全局订阅器已被其他代码初始化过，或注册过程失败。
    #[error("failed to initialize tracing subscriber: {message}")]
    InitializeSubscriber {
        /// 底层注册错误信息。
        message: String,
    },
}

/// 读取环境后解析日志配置：`RUST_LOG` 优先级最高，其次 profile，最后按调试开关取默认值。
pub(super) fn resolve_logging_config(
    profile: Option<&Profile>,
    debug_logging: bool,
) -> ResolvedLoggingConfig {
    // 空字符串等同于未设置，避免 CI 里的空变量把默认级别顶掉。
    let rust_log_override =
        env::var(EnvFilter::DEFAULT_ENV).ok().filter(|value| !value.trim().is_empty());
    resolve_logging_config_with_override(profile, debug_logging, rust_log_override)
}

/// 解析日志配置的纯函数版本，便于单元测试注入 `RUST_LOG` 覆盖值。
pub(super) fn resolve_logging_config_with_override(
    profile: Option<&Profile>,
    debug_logging: bool,
    rust_log_override: Option<String>,
) -> ResolvedLoggingConfig {
    let profile_logging = profile.and_then(|profile| profile.teamserver.logging.as_ref());
    let filter_directive = rust_log_override
        .filter(|value| !value.trim().is_empty())
        .or_else(|| profile_logging.and_then(|logging| logging.level.clone()))
        .unwrap_or_else(|| if debug_logging { "debug".to_owned() } else { "info".to_owned() });
    let format = profile_logging.and_then(|logging| logging.format).unwrap_or(if debug_logging {
        LogFormat::Pretty
    } else {
        LogFormat::Json
    });
    let file = profile_logging.and_then(|logging| {
        logging.file.as_ref().map(|file| ResolvedFileLoggingConfig {
            directory: PathBuf::from(&file.directory),
            prefix: file.prefix.clone(),
            rotation: file.rotation.unwrap_or(LogRotation::Daily),
        })
    });

    ResolvedLoggingConfig { filter_directive, format, file }
}
