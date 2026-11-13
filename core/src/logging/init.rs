use red_cell_common::config::{LogFormat, Profile};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, registry};

use super::config::{
    LoggingGuard, LoggingInitError, ResolvedLoggingConfig, resolve_logging_config,
};
use super::rotation::file_writer;

/// 初始化全局 `tracing` 订阅器。
///
/// 输出组合由 `(format, file)` 四象限决定：
/// - `Pretty`：人类可读的多行格式，带源码文件与行号，适合调试；
/// - `Json`：单行结构化日志，便于 grep 与外部采集；
/// - 带 `file` 时在上述控制台输出之外，再追加一路写文件的 subscriber layer。
///
/// 返回的 [`LoggingGuard`] 必须活到进程结束：文件 layer 的后台线程由它托管。
pub fn init_tracing(
    profile: Option<&Profile>,
    debug_logging: bool,
) -> Result<LoggingGuard, LoggingInitError> {
    let ResolvedLoggingConfig { filter_directive, format, file } =
        resolve_logging_config(profile, debug_logging);
    // 过滤指令非法时立刻失败，避免带着默认级别静默运行。
    let filter = EnvFilter::try_new(filter_directive.clone()).map_err(|error| {
        LoggingInitError::InvalidFilter {
            directive: filter_directive.clone(),
            message: error.to_string(),
        }
    })?;

    // 全局订阅器每进程只能注册一次，重复注册会返回 TryInitError。
    let init_err = |error: tracing_subscriber::util::TryInitError| {
        LoggingInitError::InitializeSubscriber { message: error.to_string() }
    };

    match (format, file) {
        // 纯控制台 + 人类可读：调试默认路径。
        (LogFormat::Pretty, None) => {
            registry()
                .with(filter)
                .with(
                    fmt::layer().pretty().with_target(false).with_file(true).with_line_number(true),
                )
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard { _file_guard: None })
        }
        // 纯控制台 + JSON：服务部署默认路径。
        (LogFormat::Json, None) => {
            registry()
                .with(filter)
                .with(fmt::layer().json().with_target(false))
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard { _file_guard: None })
        }
        // 控制台 + 文件，同为人类可读格式；文件侧关闭 ANSI 颜色转义。
        (LogFormat::Pretty, Some(file)) => {
            let (writer, guard) = file_writer(&file)?;
            registry()
                .with(filter)
                .with(
                    fmt::layer().pretty().with_target(false).with_file(true).with_line_number(true),
                )
                .with(fmt::layer().pretty().with_ansi(false).with_target(false).with_writer(writer))
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard { _file_guard: Some(guard) })
        }
        // 控制台 + 文件，同为 JSON；两路字段结构完全一致，便于按 trace 串联。
        (LogFormat::Json, Some(file)) => {
            let (writer, guard) = file_writer(&file)?;
            registry()
                .with(filter)
                .with(fmt::layer().json().with_target(false))
                .with(fmt::layer().json().with_target(false).with_writer(writer))
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard { _file_guard: Some(guard) })
        }
    }
}
