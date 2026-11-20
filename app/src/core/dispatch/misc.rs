//! 进程级杂项命令：运行状态、profile 回显、路径快照、服务端日志尾巴。
//!
//! 旧架构里这三条分别是 `GET /api/v1/health`、`GET /api/v1/profile`、
//! `GET /api/v1/debug/server-logs`。它们只读进程自身状态，不碰 agent 回连
//! 通道，所以单进程化之后既不需要 HTTP 也不需要序列化中间层：直接在这里
//! 拼出与旧接口 `data` 字段同形的 JSON。

use red_cell_common::operator::OperatorMessage;
use serde_json::{Value, json};
use smartlink_core::ListenerStatus;
use smartlink_core::ai::types::ToolError;
use smartlink_core::screen_udp::screen_udp_endpoint;

use super::{Core, DB_PROBE_TIMEOUT, DEFAULT_LOG_LINES, MAX_LOG_LINES};

/// `status.active_operators` 的固定取值。
///
/// 单机单用户模型下不存在「已连接操作员」概念，但字段必须保留：前端与
/// 监控脚本仍按旧响应解析。这里返回 0 而不是删字段，是刻意的兼容降级。
const SINGLE_USER_ACTIVE_OPERATORS: u64 = 0;

/// 健康探测通过的字符串值（与旧 `/health` 完全一致）。
const STATUS_OK: &str = "ok";

/// 健康探测失败或子系统报错时的字符串值。
const STATUS_DEGRADED: &str = "degraded";

/// 会话命令入口：命中返回 `Some`，未命中返回 `None` 交给下一个业务域。
///
/// 三个命令都是只读快照，不需要 `&mut`，也不产生后台任务。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    match command {
        "status" => Some(status(core).await),
        "profile" => Some(profile(core)),
        "paths" => Some(paths(core)),
        "debug.server_logs" => Some(server_logs(core, params)),
        _ => None,
    }
}

/// 汇总进程运行状态，等价于旧 `GET /api/v1/health`。
///
/// 数据库探测与 listener 清单取材于真实运行时；listener 读取失败不整体报错，
/// 而是降级成 `subsystem_errors` 条目，让调用方仍能看到 agent 与数据库状态。
async fn status(core: &Core) -> Result<Value, ToolError> {
    let all_agents = core.agents.list().await;
    let active = all_agents.iter().filter(|record| record.active).count() as u64;
    let total = all_agents.len() as u64;

    let mut subsystem_errors: Vec<Value> = Vec::new();
    let (running, stopped) = match core.listeners.list().await {
        Ok(listeners) => {
            let running = listeners
                .iter()
                .filter(|summary| summary.state.status == ListenerStatus::Running)
                .count() as u64;
            // 非 running 一律计入 stopped：created / stopped / error 对监控而言
            // 都表示「这个 listener 没有在接客」。
            let stopped = listeners.len() as u64 - running;
            (running, stopped)
        }
        Err(error) => {
            tracing::warn!(%error, "status：读取 listener 清单失败");
            subsystem_errors.push(json!({
                "subsystem": "listeners",
                "message": error.to_string(),
            }));
            (0, 0)
        }
    };

    let database_ok = core.db.probe(DB_PROBE_TIMEOUT).await;
    let database = if database_ok { STATUS_OK } else { STATUS_DEGRADED };
    let overall =
        if database_ok && subsystem_errors.is_empty() { STATUS_OK } else { STATUS_DEGRADED };

    // 屏幕流端点来自进程级公告，未启动 UDP 时给出默认端口 + 空主机。
    let endpoint = screen_udp_endpoint();

    Ok(json!({
        "status": overall,
        "uptime_secs": core.started_at.elapsed().as_secs(),
        "active_operators": SINGLE_USER_ACTIVE_OPERATORS,
        "agents": { "active": active, "total": total },
        "listeners": { "running": running, "stopped": stopped },
        "database": database,
        "subsystem_errors": subsystem_errors,
        "screen_udp_port": endpoint.port,
        "screen_udp_host": endpoint.host,
    }))
}

/// 回显生效中的 profile（密钥类字段本来就不在这几个结构里）。
///
/// 返回体字段与旧 `GET /api/v1/profile` 一一对应，前端无需区分新旧后端。
fn profile(core: &Core) -> Result<Value, ToolError> {
    let profile = &core.cfg;

    let http: Vec<Value> = profile
        .listeners
        .http
        .iter()
        .map(|listener| {
            json!({
                "name": &listener.name,
                // protocol 是 secure 的派生展示值，两个字段都保留以兼容旧前端。
                "protocol": if listener.secure { "https" } else { "http" },
                "host_bind": &listener.host_bind,
                "port_bind": listener.port_bind,
                "port_conn": listener.port_conn,
                "hosts": &listener.hosts,
                "secure": listener.secure,
            })
        })
        .collect();

    Ok(json!({
        "path": &core.profile_path,
        "host": &profile.teamserver.host,
        "port": profile.teamserver.port,
        "listeners": { "http": http },
        "demon": {
            "sleep": profile.demon.sleep,
            "jitter": profile.demon.jitter,
            "indirect_syscall": profile.demon.indirect_syscall,
            "stack_duplication": profile.demon.stack_duplication,
            "sleep_technique": &profile.demon.sleep_technique,
            // AMSI/ETW 默认档位：原样回显 profile 里写的字符串。
            // 没写就是 null，界面据此显示「未配置（等于关闭绕过）」；这里故意
            // 不做归一化，是为了让拼写错误在界面上看得见，而不是被悄悄当成 none。
            "amsi_etw": &profile.demon.amsi_etw_patching,
            // 注入默认落点：`execute-assembly` 等需要 fork-and-run 时拉起的进程。
            "injection": {
                "spawn64": profile.demon.injection.as_ref().and_then(|cfg| cfg.spawn64.as_deref()),
                "spawn32": profile.demon.injection.as_ref().and_then(|cfg| cfg.spawn32.as_deref()),
            },
        },
        // AI 供应商摘要：只报「连哪儿、能用哪些模型」，密钥与密钥文件内容一概不回显。
        "ai": ai_summary(profile.ai.as_ref()),
    }))
}

/// 把 profile 的 `Ai` 段压成界面可用的摘要。
///
/// 只回显供应商 ID / 显示名 / 协议 / 根地址 / 模型清单，**不读也不回传**
/// `ApiKeyEnv` 指向的值与 `ApiKeyFile` 的内容：系统信息页是只读快照，
/// 不该成为一条读取密钥的旁路。
fn ai_summary(ai: Option<&red_cell_common::config::AiConfig>) -> Value {
    // 未配置 `Ai` 段：明确告诉前端「没有内置 AI」，不丢一个空对象让界面自己猜。
    let Some(ai) = ai else {
        return json!({ "configured": false });
    };
    let providers: Vec<Value> = ai
        .providers
        .iter()
        .map(|provider| {
            json!({
                "id": &provider.id,
                // `Label` 留空时回落成 `Id`，与界面其它地方的显示规则保持一致。
                "label": if provider.label.trim().is_empty() {
                    &provider.id
                } else {
                    &provider.label
                },
                "kind": &provider.kind,
                "base_url": &provider.base_url,
                "models": &provider.models,
                "default_model": &provider.default_model,
            })
        })
        .collect();
    json!({
        "configured": true,
        "required": ai.required,
        "default_provider": &ai.default_provider,
        "providers": providers,
    })
}

/// 进程路径与存储快照，供系统信息页只读展示。
///
/// 字段全部来自启动期装配与进程自身目录推导；任何一项取不到都回落成 null，
/// 前端显示占位符，不把「未知」谎报成 0 字节或空字符串。
fn paths(core: &Core) -> Result<Value, ToolError> {
    // 数据库文件可能还没落盘（首次启动紧接打开连接、或测试用内存库），
    // 此时返回 null 让前端显示占位符。
    let database_size_bytes = database_file_size(&core.database_path);
    // 抓取结果目录与数据库同卷，供排障时直接定位产物。
    let loot_dir = core.db.loot_dir();
    // 日志目录与 `init_tracing` 共用同一处推导：exe 同级 `logs/`。
    let logs_dir = smartlink_core::logging::default_log_directory();

    Ok(json!({
        "profile_path": &core.profile_path,
        "database_path": &core.database_path,
        "database_size_bytes": database_size_bytes,
        "loot_dir": loot_dir.display().to_string(),
        "logs_dir": logs_dir.ok().map(|dir| dir.display().to_string()),
    }))
}

/// 读取数据库文件大小（字节）。
///
/// 文件不存在或不可读时返回 `None`；调用方据此展示占位符而不是 0。
fn database_file_size(path: &str) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// 解析 `lines` 参数：缺省/null 取默认值，非负整数夹紧到 `[1, MAX_LOG_LINES]`。
///
/// 0 会被抬到 1：调用方显式要 0 行没有意义，返回一条也比空数组更容易排障。
fn parse_log_lines(params: &Value) -> Result<usize, ToolError> {
    match params.get("lines") {
        // 缺省与显式 null 都走默认值，避免前端传空对象时被当成 0 行。
        None | Some(Value::Null) => Ok(DEFAULT_LOG_LINES),
        Some(Value::Number(number)) => {
            let raw = number.as_u64().ok_or_else(|| ToolError::invalid("lines 必须是非负整数"))?;
            // 上限夹紧到 MAX_LOG_LINES：一次拉一万行已经够排障，
            // 再多只会把 UI 卡住。
            Ok((raw as usize).clamp(1, MAX_LOG_LINES))
        }
        Some(_) => Err(ToolError::invalid("lines 必须是非负整数")),
    }
}

/// 取服务端日志环的尾部，等价于旧 `GET /api/v1/debug/server-logs`。
///
/// 环形缓冲只保留最近若干条，这里按时间正序返回最后 `lines` 条：
/// 前端日志面板从下往上滚，正序更符合阅读习惯。
fn server_logs(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let limit = parse_log_lines(params)?;

    let entries: Vec<Value> = core
        .bus
        .recent_teamserver_logs()
        .into_iter()
        .filter_map(|message| match message {
            OperatorMessage::TeamserverLog(log) => Some(json!({
                "timestamp": log.head.timestamp,
                "text": log.info.text,
            })),
            // 日志环里还有 agent / session 事件，本命令只取服务端自身日志。
            _ => None,
        })
        .collect();

    let start = entries.len().saturating_sub(limit);
    let tail = entries[start..].to_vec();
    let count = tail.len();

    Ok(json!({ "logs": tail, "count": count }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缺省与 null 走默认行数：前端传空对象时不能变成 0 行。
    #[test]
    fn parse_log_lines_defaults_for_missing_and_null() {
        assert_eq!(parse_log_lines(&json!({})).unwrap(), DEFAULT_LOG_LINES);
        assert_eq!(parse_log_lines(&json!({ "lines": null })).unwrap(), DEFAULT_LOG_LINES);
    }

    /// 合法整数原样透传，0 抬到 1，超限夹到上限。
    #[test]
    fn parse_log_lines_clamps_valid_integers() {
        assert_eq!(parse_log_lines(&json!({ "lines": 42 })).unwrap(), 42);
        assert_eq!(parse_log_lines(&json!({ "lines": 0 })).unwrap(), 1);
        assert_eq!(parse_log_lines(&json!({ "lines": MAX_LOG_LINES + 1 })).unwrap(), MAX_LOG_LINES);
    }

    /// 负数、浮点、字符串、布尔、数组一律按参数错误处理。
    #[test]
    fn parse_log_lines_rejects_non_integer_values() {
        for value in [json!(-1), json!(1.5), json!("100"), json!(true), json!([100])] {
            let error = parse_log_lines(&json!({ "lines": value })).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
            assert_eq!(error.message, "lines 必须是非负整数");
        }
    }

    /// 状态字段与单用户降级值保持旧响应口径，改名时测试先报警。
    #[test]
    fn status_constants_match_legacy_contract() {
        assert_eq!(SINGLE_USER_ACTIVE_OPERATORS, 0);
        assert_eq!(STATUS_OK, "ok");
        assert_eq!(STATUS_DEGRADED, "degraded");
    }
}
