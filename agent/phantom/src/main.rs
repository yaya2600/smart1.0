//! Phantom Linux agent entry point.

use anyhow::Result;
use phantom::{PhantomAgent, PhantomConfig};
use tracing::info;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if std::env::args().any(|argument| matches!(argument.as_str(), "-h" | "--help")) {
        println!("{}", PhantomConfig::usage());
        return Ok(());
    }

    tracing_subscriber::fmt().with_max_level(log_level_from_env()).init();

    let config = PhantomConfig::from_sources(std::env::args_os(), std::env::vars_os())?;
    info!("phantom agent starting");
    let mut agent = PhantomAgent::new(config)?;
    agent.run().await?;
    Ok(())
}

/// 把 `RUST_LOG` 的等级词映射为最大日志等级。
///
/// 载荷体积敏感，这里不引入 `env-filter`（会连带编译 regex）；只识别
/// error/warn/info/debug/trace 五个等级词，未设置或无法识别时按 info 处理。
fn log_level_from_env() -> tracing::Level {
    let Ok(raw) = std::env::var("RUST_LOG") else {
        return tracing::Level::INFO;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "error" => tracing::Level::ERROR,
        "warn" => tracing::Level::WARN,
        "debug" => tracing::Level::DEBUG,
        "trace" => tracing::Level::TRACE,
        _ => tracing::Level::INFO,
    }
}
