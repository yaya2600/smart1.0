use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use red_cell_common::config::{LogFormat, Profile};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, registry};

use super::config::{
    LoggingGuard, LoggingInitError, ResolvedFileLoggingConfig, ResolvedLoggingConfig,
    resolve_logging_config,
};
use super::file_writer::{LOG_DIR_NAME, MAX_FILE_BYTES, SizeRollingWriter};

/// 本次进程实际生效的文件日志目录；未启用文件日志时为 None。
///
/// 日志初始化可能因权限问题降级到别的目录，命令层要读同一份结果，
/// 否则「系统信息」与「日志页」会指向一个不存在的空目录。
static ACTIVE_LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 返回本进程实际落盘的日志目录，供系统信息页与日志页对齐显示。
pub fn active_log_directory() -> Option<PathBuf> {
    ACTIVE_LOG_DIR.get().cloned()
}

/// 候选日志目录：请求目录 → 平台用户目录 → 系统临时目录。
///
/// 出库版常被放到只读目录（如 `Program Files`），exe 同级 `logs/` 建不出来；
/// 启动直接失败会让用户彻底没有日志可查，因此按固定顺序找一个可写位置。
fn candidate_log_directories(requested: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![requested.to_path_buf()];

    #[cfg(windows)]
    {
        // Windows 约定：本地应用数据放在 %LOCALAPPDATA%，普通用户可写。
        if let Some(local) =
            std::env::var("LOCALAPPDATA").ok().filter(|value| !value.trim().is_empty())
        {
            candidates.push(PathBuf::from(local).join("SmartLink").join(LOG_DIR_NAME));
        }
    }

    #[cfg(not(windows))]
    {
        // XDG 规范：状态类文件放 $XDG_STATE_HOME，缺省 ~/.local/state。
        let state_base = std::env::var("XDG_STATE_HOME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .map(|home| PathBuf::from(home).join(".local").join("state"))
            });
        if let Some(base) = state_base {
            candidates.push(base.join("smartlink").join(LOG_DIR_NAME));
        }
    }

    candidates.push(std::env::temp_dir().join("smartlink-logs"));

    // 请求目录可能与平台目录重合，去重避免重复尝试同一路径。
    let mut unique: Vec<PathBuf> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !unique.contains(&candidate) {
            unique.push(candidate);
        }
    }
    unique
}

/// 按候选顺序打开文件写入器；第一个可用目录生效，全部失败才报错。
///
/// 成功目录与请求目录不同时用 `eprintln!` 记录降级——此刻 `tracing` 尚未初始化，
/// 用 `warn!` 只会把消息丢掉。
fn open_file_writer(
    file: &ResolvedFileLoggingConfig,
) -> Result<SizeRollingWriter, LoggingInitError> {
    let candidates = candidate_log_directories(&file.directory);
    let mut first_error: Option<std::io::Error> = None;

    for candidate in candidates {
        match SizeRollingWriter::new(&candidate, &file.prefix, MAX_FILE_BYTES) {
            Ok(writer) => {
                if candidate != file.directory {
                    eprintln!(
                        "SmartLink 日志目录不可写，已降级到 {}（原请求 {}）",
                        candidate.display(),
                        file.directory.display()
                    );
                }
                // 记录实际目录供系统信息页与日志页读取；重复初始化时保留第一次结果。
                let _ = ACTIVE_LOG_DIR.set(candidate);
                return Ok(writer);
            }
            Err(source) => {
                if first_error.is_none() {
                    first_error = Some(source);
                }
            }
        }
    }

    Err(LoggingInitError::CreateLogDirectory {
        path: file.directory.clone(),
        // 候选表至少包含请求目录；仍为空时给一个可读的兜底错误，避免 panic。
        source: first_error.unwrap_or_else(|| std::io::Error::other("日志目录候选为空")),
    })
}

/// 初始化全局 `tracing` 订阅器。
///
/// 输出组合由 `(format, file)` 四象限决定：
/// - `Pretty`：人类可读的多行格式，带源码文件与行号，适合调试；
/// - `Json`：单行结构化日志，便于 grep 与外部采集；
/// - 带 `file` 时在上述控制台输出之外，再追加一路写文件的 subscriber layer。
///
/// 文件日志默认开启（见 [`super::config::resolve_logging_config`]），
/// 单文件 50 MB、`01..=20` 循环覆盖；默认目录是 exe 同级 `logs/`，
/// 不可写时自动降级到用户目录或系统临时目录，不阻断启动。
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
