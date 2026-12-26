//! 进程级杂项命令：运行状态、路径快照、服务端日志尾巴。
//!
//! 旧架构里这三条分别是 `GET /api/v1/health`、`GET /api/v1/profile`、
//! `GET /api/v1/debug/server-logs`。它们只读进程自身状态，不碰 agent 回连
//! 通道，所以单进程化之后既不需要 HTTP 也不需要序列化中间层：直接在这里
//! 拼出与旧接口 `data` 字段同形的 JSON。

use red_cell_common::app_event::AppEvent;
use serde::Serialize;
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

/// 强类型结果序列化失败时使用的错误码；前端按此码区分「后端失败」与「回包编码失败」。
const SERIALIZE_FAILED_CODE: &str = "SERIALIZE_FAILED";

/// agent 在线 / 总数计数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerAgentCounts {
    /// 当前在线的 agent 数。
    pub active: u64,
    /// 注册表中的 agent 总数。
    pub total: u64,
}

/// listener 运行 / 停止计数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerListenerCounts {
    /// 状态为 `Running` 的 listener 数。
    pub running: u64,
    /// 非运行状态的 listener 数（created / stopped / error 均计入）。
    pub stopped: u64,
}

/// 子系统降级条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerSubsystemError {
    /// 出错子系统名（当前只有 `listeners`）。
    pub subsystem: String,
    /// 可读错误详情。
    pub message: String,
}

/// 进程运行状态强类型视图，字段与旧 `GET /api/v1/health` 同形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerHealthView {
    /// 整体状态：`ok` 或 `degraded`。
    pub status: String,
    /// 进程启动至今的秒数。
    pub uptime_secs: u64,
    /// 已连接操作员数；单机单用户模型下固定为 0，只为兼容保留字段。
    pub active_operators: u64,
    /// agent 计数。
    pub agents: ServerAgentCounts,
    /// listener 计数。
    pub listeners: ServerListenerCounts,
    /// 数据库探测结果：`ok` 或 `degraded`。
    pub database: String,
    /// listener 等子系统降级时的错误列表；正常时为空数组。
    pub subsystem_errors: Vec<ServerSubsystemError>,
    /// 屏幕流 UDP 公告端口。
    pub screen_udp_port: u16,
    /// 屏幕流 UDP 公告主机；空串表示复用当前 HTTP(S) 主机名。
    pub screen_udp_host: String,
}

/// 进程路径与存储快照强类型视图。
///
/// `database_size_bytes` 与 `logs_dir` 为 `None` 时序列化成 `null`，前端显示
/// 占位符而不会把「未知」当成 0 字节或空串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerPathsView {
    /// 启动期装配的数据目录原文。
    pub data_dir: String,
    /// 启动期装配的数据库路径原文。
    pub database_path: String,
    /// 数据库文件字节数；文件未落盘或不可读时为 `None`。
    pub database_size_bytes: Option<u64>,
    /// 抓取结果目录（与数据库同卷）。
    pub loot_dir: String,
    /// 实际生效的日志目录；推导失败时为 `None`。
    pub logs_dir: Option<String>,
}

/// 会话命令入口：命中返回 `Some`，未命中返回 `None` 交给下一个业务域。
///
/// 三个命令都是只读快照，不需要 `&mut`，也不产生后台任务。
/// 强类型 `CoreCommand` 已直连 [`status_typed`] / [`paths_typed`] /
/// [`server_logs_typed`]，这里保留为旧 JSON 参数形状的兼容层。
#[allow(dead_code)]
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    match command {
        "status" => Some(status(core).await),
        "paths" => Some(paths(core)),
        "debug.server_logs" => Some(server_logs(core, params)),
        _ => None,
    }
}

/// 强类型入口：采集进程运行状态。
pub(super) async fn status_typed(core: &Core) -> Result<Value, ToolError> {
    status(core).await
}

/// 强类型入口：采集进程路径与存储快照。
pub(super) fn paths_typed(core: &Core) -> Result<Value, ToolError> {
    paths(core)
}

/// 强类型入口：读取服务端日志环尾部；`lines` 为 `None` 时使用默认行数。
pub(super) fn server_logs_typed(core: &Core, lines: Option<u64>) -> Result<Value, ToolError> {
    render_server_logs(core, normalize_log_lines(lines))
}

/// 汇总进程运行状态：Tauri 命令与 `status` 会话命令共用的强类型入口。
impl Core {
    /// 采集运行状态快照，字段形状等价于旧 `GET /api/v1/health`。
    ///
    /// 数据库探测与 listener 清单取材于真实运行时；listener 读取失败不整体报错，
    /// 而是降级成 `subsystem_errors` 条目，让调用方仍能看到 agent 与数据库状态。
    pub async fn server_health_typed(&self) -> Result<ServerHealthView, ToolError> {
        let all_agents = self.agents.list().await;
        let active = all_agents.iter().filter(|record| record.active).count() as u64;
        let total = all_agents.len() as u64;

        let mut subsystem_errors: Vec<ServerSubsystemError> = Vec::new();
        let (running, stopped) = match self.listeners.list().await {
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
                subsystem_errors.push(ServerSubsystemError {
                    subsystem: "listeners".to_owned(),
                    message: error.to_string(),
                });
                (0, 0)
            }
        };

        let database_ok = self.db.probe(DB_PROBE_TIMEOUT).await;
        let database = if database_ok { STATUS_OK } else { STATUS_DEGRADED };
        let overall =
            if database_ok && subsystem_errors.is_empty() { STATUS_OK } else { STATUS_DEGRADED };

        // 屏幕流端点来自进程级公告，未启动 UDP 时给出默认端口 + 空主机。
        let endpoint = screen_udp_endpoint();

        Ok(ServerHealthView {
            status: overall.to_owned(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            active_operators: SINGLE_USER_ACTIVE_OPERATORS,
            agents: ServerAgentCounts { active, total },
            listeners: ServerListenerCounts { running, stopped },
            database: database.to_owned(),
            subsystem_errors,
            screen_udp_port: endpoint.port,
            screen_udp_host: endpoint.host,
        })
    }

    /// 采集进程路径与存储快照，供系统信息页只读展示。
    ///
    /// 字段全部来自启动期装配与进程自身目录推导；取不到的大小 / 目录保持
    /// `None`，序列化为 null，前端显示占位符而不是谎报成 0 字节或空字符串。
    pub fn server_paths_typed(&self) -> ServerPathsView {
        // 数据库文件可能还没落盘（首次启动紧接打开连接、或测试用内存库），
        // 此时保持 None 让前端显示占位符。
        let database_size_bytes = database_file_size(&self.database_path);
        // 抓取结果目录与数据库同卷，供排障时直接定位产物。
        let loot_dir = self.db.loot_dir();
        // 日志目录与 `init_tracing` 共用同一处推导；降级后取实际生效目录。
        let logs_dir = smartlink_core::logging::active_log_directory()
            .or_else(|| smartlink_core::logging::default_log_directory().ok());

        ServerPathsView {
            data_dir: self.data_dir.clone(),
            database_path: self.database_path.clone(),
            database_size_bytes,
            loot_dir: loot_dir.display().to_string(),
            logs_dir: logs_dir.map(|dir| dir.display().to_string()),
        }
    }

    /// 从 agent 下载文件并入队任务，返回 `{ task_id }`。
    ///
    /// 实现在 `dispatch::transfer`，与 `agent.download` 会话命令共用同一份逻辑；
    /// 供 Tauri `agent_download` 强类型直调。
    pub async fn agent_download_typed(
        &self,
        agent_id: &str,
        remote_path: &str,
    ) -> Result<Value, ToolError> {
        super::transfer::agent_download(self, agent_id, remote_path).await
    }
}

/// 把强类型视图序列化成旧接口同形 JSON。
fn view_json<T: Serialize>(view: &T, what: &str) -> Result<Value, ToolError> {
    serde_json::to_value(view).map_err(|error| {
        ToolError::api(SERIALIZE_FAILED_CODE, format!("序列化 {what} 失败：{error}"))
    })
}

/// 汇总进程运行状态，等价于旧 `GET /api/v1/health`。
async fn status(core: &Core) -> Result<Value, ToolError> {
    view_json(&core.server_health_typed().await?, "运行状态")
}

/// 进程路径与存储快照，供系统信息页只读展示。
fn paths(core: &Core) -> Result<Value, ToolError> {
    view_json(&core.server_paths_typed(), "进程路径")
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
        None | Some(Value::Null) => Ok(normalize_log_lines(None)),
        Some(Value::Number(number)) => {
            let raw = number.as_u64().ok_or_else(|| ToolError::invalid("lines 必须是非负整数"))?;
            Ok(normalize_log_lines(Some(raw)))
        }
        Some(_) => Err(ToolError::invalid("lines 必须是非负整数")),
    }
}

/// 把原始行数归一成 `[1, MAX_LOG_LINES]`；`None` 回落默认值。
fn normalize_log_lines(raw: Option<u64>) -> usize {
    match raw {
        None => DEFAULT_LOG_LINES,
        // 上限夹紧到 MAX_LOG_LINES：一次拉一万行已经够排障，
        // 再多只会把 UI 卡住。
        Some(raw) => usize::try_from(raw).unwrap_or(usize::MAX).clamp(1, MAX_LOG_LINES),
    }
}

/// 取服务端日志环的尾部，等价于旧 `GET /api/v1/debug/server-logs`。
///
/// 环形缓冲只保留最近若干条，这里按时间正序返回最后 `lines` 条：
/// 前端日志面板从下往上滚，正序更符合阅读习惯。
fn server_logs(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let limit = parse_log_lines(params)?;
    render_server_logs(core, limit)
}

/// 按已归一化的行数渲染服务端日志尾部。
fn render_server_logs(core: &Core, limit: usize) -> Result<Value, ToolError> {
    let entries: Vec<Value> = core
        .bus
        .recent_teamserver_logs()
        .into_iter()
        .filter_map(|message| match message {
            AppEvent::TeamserverLog(log) => Some(json!({
                "timestamp": log.meta.timestamp,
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

    /// 强类型运行状态序列化后字段名与旧 `/health` 完全一致。
    #[tokio::test]
    async fn server_health_typed_serializes_legacy_shape() {
        let core = Core::new_for_test().await;
        let view = core.server_health_typed().await.expect("空运行时状态采集不能失败");
        let value = serde_json::to_value(&view).expect("状态视图必须可序列化");

        assert_eq!(value["status"], "ok");
        assert_eq!(value["active_operators"], 0);
        assert_eq!(value["agents"]["active"], 0);
        assert_eq!(value["agents"]["total"], 0);
        assert_eq!(value["listeners"]["running"], 0);
        assert_eq!(value["listeners"]["stopped"], 0);
        assert_eq!(value["database"], "ok");
        assert_eq!(value["subsystem_errors"], json!([]));
        assert!(value["uptime_secs"].is_number());
        assert!(value["screen_udp_port"].is_number());
        assert!(value["screen_udp_host"].is_string());
    }

    /// 强类型路径快照序列化后缺失文件大小与日志目录均为 null。
    #[tokio::test]
    async fn server_paths_typed_serializes_null_semantics() {
        let core = Core::new_for_test().await;
        let view = core.server_paths_typed();
        let value = serde_json::to_value(&view).expect("路径视图必须可序列化");

        assert_eq!(value["data_dir"], "data");
        assert_eq!(value["database_path"], "data/test.sqlite");
        assert_eq!(value["database_size_bytes"], Value::Null);
        assert!(value["loot_dir"].as_str().is_some_and(|dir| dir.ends_with("loot")));
        assert!(value["logs_dir"].is_string() || value["logs_dir"].is_null());
    }

    /// JSON 适配层与强类型方法必须给出同一份结果。
    #[tokio::test]
    async fn session_routes_reuse_typed_views() {
        let core = Core::new_for_test().await;
        let health = handle(&core, "status", &json!({}))
            .await
            .expect("status 必须命中杂项域")
            .expect("status 必须成功");
        let typed_health =
            serde_json::to_value(core.server_health_typed().await.expect("强类型状态"))
                .expect("状态视图可序列化");
        assert_eq!(health, typed_health);

        let paths = handle(&core, "paths", &json!({}))
            .await
            .expect("paths 必须命中杂项域")
            .expect("paths 必须成功");
        let typed_paths =
            serde_json::to_value(core.server_paths_typed()).expect("路径视图可序列化");
        assert_eq!(paths, typed_paths);
    }

    /// 下载强类型入口与 `agent.download` 共用同一套参数校验与错误文案。
    #[tokio::test]
    async fn agent_download_typed_keeps_error_messages() {
        let core = Core::new_for_test().await;
        let error = core
            .agent_download_typed("not-an-id", "/tmp/a")
            .await
            .expect_err("非法 agent_id 必须被拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("agent_id"), "错误说明必须点名字段：{}", error.message);
    }
}
