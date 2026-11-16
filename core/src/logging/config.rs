use std::env;
use std::path::PathBuf;

use red_cell_common::config::{LogFormat, Profile};
use thiserror::Error;
use tracing_subscriber::EnvFilter;

use super::file_writer::{LOG_DIR_NAME, default_log_directory, default_log_prefix};

/// 日志初始化后必须持有的守卫对象。
///
/// 文件日志现在是同步写入（每条记录直接写文件），没有后台刷盘线程，
/// 守卫本身不再托管资源；保留类型是为了让调用方把「日志已初始化」
/// 挂在一个必须活到进程退出的值上，将来换成异步 writer 也不用改签名。
#[derive(Debug, Default)]
pub struct LoggingGuard;

impl LoggingGuard {
    /// 构造一个空守卫，仅供单测装配使用。
    ///
    /// 单测不落盘，也就不需要真实日志后端；生产路径必须走 `init_tracing()`。
    #[doc(hidden)]
    #[must_use]
    pub fn idle_for_test() -> Self {
        Self
    }
}

/// 从 profile 与环境变量解析出的最终日志配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedLoggingConfig {
    /// `tracing_subscriber::EnvFilter` 指令，例如 `info` 或 `smartlink_core=debug`。
    pub(super) filter_directive: String,
    /// 控制台与文件共用的输出格式。
    pub(super) format: LogFormat,
    /// 文件输出配置；`None` 表示只写控制台（当前解析结果恒为 `Some`）。
    pub(super) file: Option<ResolvedFileLoggingConfig>,
}

/// 文件日志的解析结果。
///
/// 出库版的命名、滚动粒度和保留数量都写死在 [`super::file_writer`] 里：
/// 单文件 50 MB、`01..=20` 循环覆盖，不再读取 profile 的时间滚动字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedFileLoggingConfig {
    /// 日志目录绝对或相对路径。
    pub(super) directory: PathBuf,
    /// 日志文件名前缀，最终文件名形如 `<prefix>.NN.log`。
    pub(super) prefix: String,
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
    /// 日志文件打开失败（目录可用但文件被占用、磁盘只读等）。
    #[error("failed to open log file under `{path}`: {source}")]
    OpenLogFile {
        /// 日志文件所在目录。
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
    let file = match profile_logging.and_then(|logging| logging.file.as_ref()) {
        Some(file) => ResolvedFileLoggingConfig {
            directory: PathBuf::from(&file.directory),
            prefix: file.prefix.clone(),
        },
        None => ResolvedFileLoggingConfig {
            // profile 没写 `Logging.File` 时也要落盘：出库版通常没有控制台，
            // 现场只能靠 exe 同级 `logs/` 复盘，默认路径由写入器统一给出。
            directory: default_log_directory().unwrap_or_else(|_| PathBuf::from(LOG_DIR_NAME)),
            prefix: default_log_prefix(),
        },
    };

    ResolvedLoggingConfig { filter_directive, format, file: Some(file) }
}
