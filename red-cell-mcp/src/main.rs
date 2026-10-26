//! `red-cell-mcp` 可执行入口：初始化日志、解析配置、启动 stdio 消息循环。
//!
//! 这里刻意保持“无模型、无主循环”：本进程只是 MCP Host 与 teamserver REST
//! 之间的翻译层，不保存业务状态、不执行推理。写工具必须经过本机人工审批，
//! 模型无法自我批准。
//!
//! stdout 是 JSON-RPC 通道，任何日志、错误都必须写 stderr，
//! 否则 MCP Host 会把日志当成协议消息而解析失败。

// 测试代码允许 unwrap：workspace 的 deny 是给生产代码兜底的。
#![cfg_attr(test, allow(clippy::unwrap_used))]

use std::process::ExitCode;
use std::time::Duration;

use ai_core::approval::{self, ApprovalStore};
use ai_core::call_log::CallLogStore;
use ai_core::client::TeamserverClient;
use ai_core::config::{self, ConfigOverrides};
use ai_core::policy;
use ai_core::result::ResultStore;
use clap::Parser;

mod server;
mod tools;

/// 日志过滤环境变量，MCP Host 可以在启动配置里设置它。
const LOG_ENV: &str = "RUST_LOG";
/// 未设置 `RUST_LOG` 时的默认级别：INFO 足以复盘一次请求路径。
const DEFAULT_LOG_FILTER: &str = "info";
/// 启动失败的进程退出码：非 0 让 MCP Host 明确知道本 server 不可用。
const EXIT_STARTUP_FAILURE: u8 = 1;
/// 结果库后台清理周期：每小时扫一次过期结果，避免长期运行的进程堆积。
const RESULT_MAINTENANCE_PERIOD: Duration = Duration::from_secs(60 * 60);

/// 命令行参数。
///
/// 所有参数都可以用环境变量代替：MCP Host 的配置里通常更愿意写 `env`，
/// 因为命令行会出现在进程列表里，token 放在那里等于公开。
#[derive(Debug, Parser)]
#[command(
    name = "red-cell-mcp",
    version,
    about = "SmartLink MCP server（stdio JSON-RPC，读写 + 人工审批）",
    long_about = "把 MCP tools/call 转发到 SmartLink teamserver 的 REST 接口。\n只读工具可直接调用；写工具第一次只返回 APPROVAL_REQUIRED，\n必须由操作员在本机执行 red-cell-cli ai approvals 批准后重试。\n\n配置优先级：命令行参数 > 环境变量 > 配置文件。\nstdout 只输出 JSON-RPC，日志全部写 stderr。"
)]
struct Cli {
    /// teamserver 基地址，例如 https://127.0.0.1:50000
    #[arg(long, env = ai_core::config::ENV_SERVER, value_name = "URL")]
    server: Option<String>,
    /// REST API token（放进 x-api-key 头）
    #[arg(
        long,
        env = ai_core::config::ENV_TOKEN,
        value_name = "TOKEN",
        hide_env_values = true
    )]
    token: Option<String>,
    /// HTTP 请求超时，单位秒
    #[arg(long, value_name = "SECONDS")]
    timeout: Option<u64>,
}

/// 启动阶段可能出现的错误。
#[derive(Debug, thiserror::Error)]
enum StartupError {
    /// 配置缺失或配置文件不可读。
    #[error("配置解析失败：{0}")]
    Config(#[from] config::ConfigError),
    /// token 含非法字符、HTTP 客户端构造失败或审批库初始化失败。
    #[error("初始化失败：{0}")]
    Core(#[from] ai_core::error::ToolError),
    /// stdio 读写失败。
    #[error("MCP server 运行失败：{0}")]
    Server(#[from] server::ServerError),
}

#[tokio::main]
async fn main() -> ExitCode {
    init_logging();
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::from(EXIT_STARTUP_FAILURE)
        }
    }
}

/// 把命令行参数交给 `ai-core` 做最终解析，然后进入消息循环。
async fn run(cli: Cli) -> Result<(), StartupError> {
    let overrides =
        ConfigOverrides { server: cli.server, token: cli.token, timeout_secs: cli.timeout };
    let config = config::resolve(overrides)?;
    tracing::info!(
        server = %config.server,
        timeout_secs = config.timeout_secs,
        "配置解析完成（token 不写日志）"
    );
    let client = TeamserverClient::new(&config)?;
    let approvals = ApprovalStore::from_env()?;
    let operator = approval::operator_from_env();
    tracing::info!(
        operator = %operator,
        approvals = %approvals.path().display(),
        "审批库就绪（写工具必须由操作员在本机批准）"
    );
    let results = ResultStore::from_env();
    let removed = results.purge_expired();
    tracing::info!(
        results = %results.root().display(),
        ttl_secs = results.ttl_secs(),
        removed,
        "结果库就绪（大工具输出落盘，按句柄分页回读）"
    );
    spawn_result_maintenance(results.clone());
    let calls = CallLogStore::from_env();
    tracing::info!(
        calls = %calls.path().display(),
        "调用记录库就绪（只记元数据，不记参数与输出正文）"
    );
    let write_tools = policy::write_tools_enabled();
    tracing::info!(write_tools, "写工具总开关（{}，缺省开启）", policy::ENV_WRITE_TOOLS);
    server::serve(client, approvals, results, operator, calls, write_tools).await?;
    tracing::info!("stdin 已关闭，MCP server 正常退出");
    Ok(())
}

/// 结果库后台维护：每小时清理一次过期结果。
///
/// 启动时已经同步清理过一轮，这里先跳过第一次立即触发，避免重复扫描。
fn spawn_result_maintenance(results: ResultStore) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(RESULT_MAINTENANCE_PERIOD);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let removed = results.purge_expired();
            if removed > 0 {
                tracing::info!(removed, "结果库清理过期结果");
            }
        }
    });
}

/// 初始化日志：只写 stderr，默认 INFO。
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env(LOG_ENV)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
}
