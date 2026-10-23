//! master 进程日志：stderr + exe 同级 `logs/` 每日滚动。
//!
//! 与 teamserver / client 的日志规范保持一致：默认 INFO，文件名
//! `master-YYYYMMDD.log`，保留最近 20 个文件。`RUST_LOG` 可临时覆盖级别。

use std::path::PathBuf;
use std::sync::OnceLock;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt};

/// 日志文件保留个数：与仓库规范 `01..20` 的 FIFO 覆盖一致。
const LOG_FILES_TO_KEEP: usize = 20;

/// 日志文件名前缀。
const LOG_FILE_PREFIX: &str = "master";

/// 非阻塞文件写入的后台线程句柄；必须活到进程结束，否则退出前会丢日志。
static FILE_LOG_GUARD: OnceLock<WorkerGuard> = OnceLock::new();

/// 初始化全局日志订阅者；重复调用不会再注册第二个订阅者。
pub fn init() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr_layer = fmt::layer().with_writer(std::io::stderr).with_ansi(true);

    match rolling_file_appender() {
        Ok((file_writer, guard)) => {
            let _ = FILE_LOG_GUARD.set(guard);
            let file_layer = fmt::layer().with_writer(file_writer).with_ansi(false);
            if let Err(error) =
                Registry::default().with(filter).with(stderr_layer).with(file_layer).try_init()
            {
                eprintln!("master: 日志订阅者初始化失败（可能已初始化）：{error}");
            }
        }
        Err(error) => {
            // 文件日志不可用时仍要保留 stderr，否则连启动失败原因都看不到。
            if let Err(init_error) = Registry::default().with(filter).with(stderr_layer).try_init()
            {
                eprintln!("master: 日志订阅者初始化失败：{init_error}");
            }
            tracing::warn!(%error, "master: 文件日志不可用，仅输出到 stderr");
        }
    }
}

/// 创建 `logs/` 下的每日滚动写入器。
fn rolling_file_appender()
-> Result<(tracing_appender::non_blocking::NonBlocking, WorkerGuard), std::io::Error> {
    let log_dir = log_directory();
    std::fs::create_dir_all(&log_dir)?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .filename_suffix("log")
        .max_log_files(LOG_FILES_TO_KEEP)
        .build(log_dir)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(tracing_appender::non_blocking(appender))
}

/// 日志目录：可执行文件同级 `logs/`；取不到 exe 路径时退回当前目录。
fn log_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("logs")
}
