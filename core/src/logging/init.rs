use red_cell_common::config::{LogFormat, Profile};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, registry};

use super::config::{
    LoggingGuard, LoggingInitError, ResolvedFileLoggingConfig, ResolvedLoggingConfig,
    resolve_logging_config,
};
use super::file_writer::{MAX_FILE_BYTES, SizeRollingWriter};

/// 按解析结果打开文件日志写入器。
///
/// 目录与文件分两步报错：目录建不出来时错误信息直接指向目录（部署侧多半是权限问题），
/// 目录可用但文件打不开时指向具体目录，由日志系统继续报底层 IO 原因。
fn open_file_writer(
    file: &ResolvedFileLoggingConfig,
) -> Result<SizeRollingWriter, LoggingInitError> {
    std::fs::create_dir_all(&file.directory).map_err(|source| {
        LoggingInitError::CreateLogDirectory { path: file.directory.clone(), source }
    })?;
    SizeRollingWriter::new(&file.directory, &file.prefix, MAX_FILE_BYTES)
        .map_err(|source| LoggingInitError::OpenLogFile { path: file.directory.clone(), source })
}

/// 初始化全局 `tracing` 订阅器。
///
/// 输出组合由 `(format, file)` 四象限决定：
/// - `Pretty`：人类可读的多行格式，带源码文件与行号，适合调试；
/// - `Json`：单行结构化日志，便于 grep 与外部采集；
/// - 带 `file` 时在上述控制台输出之外，再追加一路写文件的 subscriber layer。
///
/// 文件日志默认开启（见 [`super::config::resolve_logging_config`]），
/// 单文件 50 MB、`01..=20` 循环覆盖，路径固定在 exe 同级 `logs/`。
pub fn init_tracing(
    profile: Option<&Profile>,
    debug_logging: bool,
) -> Result<LoggingGuard, LoggingInitError> {
    init_tracing_with_filter_override(profile, debug_logging, None)
}

/// 同 [`init_tracing`]，但可由调用方强制指定过滤指令。
///
/// `filter_override = Some("info")` 时完全忽略外部 `RUST_LOG` 与 profile 里的级别：
/// 桌面端从快捷方式/终端启动会继承 `RUST_LOG=warn` 一类的值，默认 INFO 被整体压掉后
/// 现场日志几乎为空，看起来像没启动。生产入口固定传内置级别（调试 `debug`、发布 `info`），
/// 其它嵌入方仍走 [`init_tracing`] 保留环境变量优先级。
pub fn init_tracing_with_filter_override(
    profile: Option<&Profile>,
    debug_logging: bool,
    filter_override: Option<&str>,
) -> Result<LoggingGuard, LoggingInitError> {
    let mut resolved = resolve_logging_config(profile, debug_logging);
    if let Some(directive) = filter_override {
        resolved.filter_directive = directive.to_owned();
    }
    let ResolvedLoggingConfig { filter_directive, format, file } = resolved;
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
        // 纯控制台 + 人类可读：只有调用方显式要求不落盘时才会走到这里。
        (LogFormat::Pretty, None) => {
            registry()
                .with(filter)
                .with(
                    fmt::layer().pretty().with_target(false).with_file(true).with_line_number(true),
                )
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard)
        }
        // 纯控制台 + JSON：同上，保底分支。
        (LogFormat::Json, None) => {
            registry()
                .with(filter)
                .with(fmt::layer().json().with_target(false))
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard)
        }
        // 控制台 + 文件，同为人类可读格式；文件侧关闭 ANSI 颜色转义。
        (LogFormat::Pretty, Some(file)) => {
            let writer = open_file_writer(&file)?;
            registry()
                .with(filter)
                .with(
                    fmt::layer().pretty().with_target(false).with_file(true).with_line_number(true),
                )
                .with(fmt::layer().pretty().with_ansi(false).with_target(false).with_writer(writer))
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard)
        }
        // 控制台 + 文件，同为 JSON；两路字段结构完全一致，便于按 trace 串联。
        (LogFormat::Json, Some(file)) => {
            let writer = open_file_writer(&file)?;
            registry()
                .with(filter)
                .with(fmt::layer().json().with_target(false))
                .with(fmt::layer().json().with_target(false).with_writer(writer))
                .try_init()
                .map_err(init_err)?;

            Ok(LoggingGuard)
        }
    }
}
