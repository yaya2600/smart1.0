//! MCP 客户端中枢：服务器配置的增删改查、连接建立、工具发现与工具调用。
//!
//! 设计取舍：
//! 1. 单进程单用户，所以进程内只保留一个共享 `McpHub`（[`McpHub::global`]）。
//!    四个 Tauri 命令各自调用时拿到的都是同一个实例，连接与工具缓存才能
//!    跨命令存活；`tools::definitions()` 也能从全局实例同步读到已发现工具。
//! 2. 配置写 `ts_settings`，敏感 env 值单独按 `ai.mcp.secret.<server>.<key>`
//!    落库；列表回显永远是 `***`。
//! 3. 每台服务器独立连接、独立记录状态与错误；任何一台超时 / 崩溃只影响
//!    自己的工具，不 panic、不拖累其它服务器，也不影响 AI 主循环。

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{info, warn};

use crate::ai::types::{ToolDefinition, ToolError, ToolOutcome};
use crate::database::settings::SettingsRepository;

use super::config::{
    KEY_MCP_SECRET_PREFIX, KEY_MCP_SERVERS, MCP_NAME_SEPARATOR, MCP_TOOL_PREFIX, McpServerConfig,
    McpTransport, SECRET_PLACEHOLDER, parse_servers,
};
use super::transport::{Connection, MCP_ERROR_TIMEOUT, MCP_UNSUPPORTED_TRANSPORT};

/// 进程内共享实例；单用户形态下全局一份即可。
static GLOBAL_HUB: OnceLock<Arc<McpHub>> = OnceLock::new();

/// 服务器连接状态；序列化值必须与 `master/src/lib/mcpApi.ts` 保持一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum McpServerStatus {
    /// 握手与工具发现都成功，当前可调用。
    Connected,
    /// 最近一次连接 / 调用失败；`lastError` 有具体原因。
    Error,
    /// 配置存在但用户停用；不连接、不暴露工具。
    Disabled,
    /// 还没刷新过，状态未知。
    Unknown,
}

/// 发给前端的服务器展示态。
///
/// 字段名按 camelCase 序列化，和 TypeScript 侧的 `McpServerView` 逐字对齐；
/// 环境变量的真实值不在这里出现。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerView {
    /// 服务器名；工具名前缀是 `mcp__<name>__`。
    pub name: String,
    /// 传输方式。
    pub transport: McpTransport,
    /// stdio 启动命令；非 stdio 为 `None`。
    pub command: Option<String>,
    /// http / sse 地址；非 http / sse 为 `None`。
    pub url: Option<String>,
    /// 是否启用。
    pub enabled: bool,
    /// 当前连接状态。
    pub status: McpServerStatus,
    /// 已发现工具数量。
    pub tool_count: usize,
    /// 最近一次错误摘要；正常时为 `None`。
    pub last_error: Option<String>,
}

/// 一台服务器已发现的工具。
#[derive(Debug, Clone)]
struct DiscoveredTool {
    /// 加了 `mcp__<server>__` 前缀、可直接交给模型的工具定义。
    definition: ToolDefinition,
}

/// 一台服务器的展示快照；连接状态与工具缓存都在这里。
#[derive(Debug, Clone)]
struct ServerSnapshot {
    /// 连接状态。
    status: McpServerStatus,
    /// 已发现工具。
    tools: Vec<DiscoveredTool>,
    /// 最近一次错误摘要。
    last_error: Option<String>,
}

/// 一条活连接；刷新时整体替换，失败时整体丢弃。
struct LiveServer {
    /// 传输对象；同一服务器同一时刻只有这一条。
    connection: Connection,
}

/// 所有已执行 configure 的入口都从这里拿共享实例。
pub struct McpHub {
    /// 设置表读写入口；池克隆很便宜。
    settings: SettingsRepository,
    /// 活连接；按服务器名索引。
    live: AsyncMutex<HashMap<String, LiveServer>>,
    /// 展示快照；读多写少，用同步锁让 `tools()` 可以同步返回。
    snapshot: StdMutex<RwLock<HashMap<String, ServerSnapshot>>>,
}

impl McpHub {
    /// 新建一个孤立实例；测试或脚本直接调用时使用。
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            settings: SettingsRepository::new(pool),
            live: AsyncMutex::new(HashMap::new()),
            snapshot: StdMutex::new(RwLock::new(HashMap::new())),
        }
    }

    /// 取进程内共享实例；第一次调用时用当前连接池初始化。
    ///
    /// 单用户单进程下配置只有一个来源（同一个 SQLite 池），因此忽略后续
    /// 传入的不同池是安全的；这也让 `tools::definitions()` 无需参数即可
    /// 读到同一份工具缓存。
    pub fn global(pool: SqlitePool) -> Arc<Self> {
        GLOBAL_HUB.get_or_init(|| Arc::new(Self::new(pool))).clone()
    }

    /// 已初始化的共享实例；未初始化时返回 `None`。
    pub fn current() -> Option<Arc<Self>> {
        GLOBAL_HUB.get().cloned()
    }

    // ─── 列表与配置 ────────────────────────────────────────────────────────

    /// 列出全部服务器；配置从设置表读，状态从内存快照读。
    pub async fn list_servers(&self) -> Result<Vec<McpServerView>, String> {
        let configs = self.load_configs().await?;
        let snapshots = self.snapshot_map();
        Ok(configs.iter().map(|config| Self::view(config, snapshots.get(&config.name))).collect())
    }

    /// 新增或同名更新一台服务器，然后立刻尝试连接。
    ///
    /// 返回完整列表而不是单条：前端一次刷新整块状态，少一次往返。
    pub async fn add_server(&self, value: &Value) -> Result<Vec<McpServerView>, String> {
        let config = McpServerConfig::from_value(value)?;
        config.validate()?;
        let mut configs = self.load_configs().await?;
        let previous = configs.iter().find(|item| item.name == config.name).cloned();

        // 真实 env 值另存；占位符表示「用户没改」，保留旧密钥。
        for (env_key, env_value) in &config.env {
            if env_value == SECRET_PLACEHOLDER {
                continue;
            }
            let secret_key = McpServerConfig::secret_key(&config.name, env_key);
            self.settings.set(&secret_key, env_value).await.map_err(|err| err.to_string())?;
        }
        // 新配置里删掉的 env 键，把对应密钥一并清掉，避免旧 token 留在库里。
        if let Some(previous) = &previous {
            for env_key in previous.env.keys() {
                if !config.env.contains_key(env_key) {
                    let secret_key = McpServerConfig::secret_key(&config.name, env_key);
                    self.settings.delete(&secret_key).await.map_err(|err| err.to_string())?;
                }
            }
        }

        let stored = config.stored();
        match configs.iter_mut().find(|item| item.name == stored.name) {
            Some(slot) => *slot = stored,
            None => configs.push(stored),
        }
        self.save_configs(&configs).await?;
        info!(server = %config.name, "MCP 服务器配置已保存");

        // 连接失败只记录在该服务器的 `lastError` 上，不阻断保存。
        self.refresh(Some(config.name)).await?;
        self.list_servers().await
    }

    /// 删除一台服务器及其全部 secret 键。
    pub async fn remove_server(&self, name: &str) -> Result<Vec<McpServerView>, String> {
        let mut configs = self.load_configs().await?;
        let Some(index) = configs.iter().position(|item| item.name == name) else {
            return Err(format!("NOT_FOUND: MCP 服务器 `{name}` 不存在"));
        };
        configs.remove(index);
        self.save_configs(&configs).await?;

        // secret 键没有单独索引；全表读一次按前缀过滤，单用户库规模很小。
        let prefix = format!("{KEY_MCP_SECRET_PREFIX}{name}.");
        let all = self.settings.load_all().await.map_err(|err| err.to_string())?;
        for key in all.keys().filter(|key| key.starts_with(&prefix)) {
            self.settings.delete(key).await.map_err(|err| err.to_string())?;
        }

        self.drop_live(name).await;
        self.set_snapshot(
            name,
            ServerSnapshot {
                status: McpServerStatus::Unknown,
                tools: Vec::new(),
                last_error: None,
            },
            true,
        );
        info!(server = %name, "MCP 服务器已删除");
        self.list_servers().await
    }

    /// 重连并刷新工具清单；`name` 为 `None` 时刷新全部。
    ///
    /// 单台失败不会让整个调用失败：失败写进该服务器的 `lastError`，
    /// 其余服务器照常连接。
    pub async fn refresh(&self, name: Option<String>) -> Result<Vec<McpServerView>, String> {
        let configs = self.load_configs().await?;
        if let Some(target) = &name
            && !configs.iter().any(|item| &item.name == target)
        {
            return Err(format!("NOT_FOUND: MCP 服务器 `{target}` 不存在"));
        }
        let targets: Vec<McpServerConfig> = configs
            .into_iter()
            .filter(|config| name.as_deref().is_none_or(|target| config.name == target))
            .collect();
        for config in targets {
            self.refresh_one(&config).await;
        }
        self.list_servers().await
    }

    // ─── 工具 ──────────────────────────────────────────────────────────────

    /// 已发现工具的定义列表；同步读快照，供 `tools::definitions()` 合并。
    #[must_use]
    pub fn tools(&self) -> Vec<ToolDefinition> {
        let snapshots = self.snapshot_map();
        let mut tools = Vec::new();
        for snapshot in snapshots.values() {
            if snapshot.status != McpServerStatus::Connected {
                continue;
            }
            for tool in &snapshot.tools {
                tools.push(tool.definition.clone());
            }
        }
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        tools
    }

    /// 调用一个带前缀的 MCP 工具。
    ///
    /// 参数里的凭据原样送给服务器（否则工具无法工作）；脱敏由工具层的
    /// 日志与回执负责，这里不修改真实执行参数。
    pub async fn call_tool(
        &self,
        qualified_name: &str,
        args: &Value,
    ) -> Result<ToolOutcome, ToolError> {
        let rest = qualified_name
            .strip_prefix(MCP_TOOL_PREFIX)
            .ok_or_else(|| ToolError::invalid(format!("不是 MCP 工具名: `{qualified_name}`")))?;
        let (server, raw_tool) = rest.split_once(MCP_NAME_SEPARATOR).ok_or_else(|| {
            ToolError::invalid(format!(
                "MCP 工具名 `{qualified_name}` 不合法，应为 `mcp__<server>__<tool>`"
            ))
        })?;
        if server.is_empty() || raw_tool.is_empty() {
            return Err(ToolError::invalid(format!(
                "MCP 工具名 `{qualified_name}` 缺少服务器名或工具名"
            )));
        }

        // 快照说没连上就先重连一次；连接失败会把原因留在 lastError。
        if self.status_of(server) != Some(McpServerStatus::Connected) {
            let _ = self.refresh(Some(server.to_owned())).await;
        }

        let mut live = self.live.lock().await;
        let Some(entry) = live.get_mut(server) else {
            drop(live);
            let detail = self.last_error_of(server).unwrap_or_else(|| "连接不存在".to_owned());
            return Err(ToolError::new(
                "MCP_UNAVAILABLE",
                format!("MCP 服务器 `{server}` 未连接：{detail}"),
            ));
        };

        match entry.connection.call_tool(raw_tool, args).await {
            Ok(value) => {
                drop(live);
                let is_error = value.get("isError").and_then(Value::as_bool).unwrap_or(false);
                // 结构化回包保留 MCP 的 isError 语义，交给模型自行判断；
                // 传输层失败才映射成 ToolError。
                Ok(ToolOutcome::text(json!({
                    "server": server,
                    "tool": raw_tool,
                    "isError": is_error,
                    "content": value.get("content").cloned().unwrap_or(Value::Null),
                })))
            }
            Err(err) => {
                // 一条连接出错就整体丢弃，避免下一次调用继续卡在坏管道上。
                live.remove(server);
                drop(live);
                warn!(server, error = %err, "MCP 工具调用失败，连接已丢弃");
                self.set_snapshot(
                    server,
                    ServerSnapshot {
                        status: McpServerStatus::Error,
                        tools: Vec::new(),
                        last_error: Some(err.clone()),
                    },
                    false,
                );
                if err.contains(MCP_ERROR_TIMEOUT) {
                    Err(ToolError::timeout(format!("MCP 工具 `{qualified_name}` 超时：{err}")))
                } else if err.contains(MCP_UNSUPPORTED_TRANSPORT) {
                    Err(ToolError::api(
                        MCP_UNSUPPORTED_TRANSPORT,
                        format!("MCP 工具 `{qualified_name}` 不可用：{err}"),
                    ))
                } else {
                    Err(ToolError::api(
                        "MCP_TOOL_FAILED",
                        format!("MCP 工具 `{qualified_name}` 调用失败：{err}"),
                    ))
                }
            }
        }
    }

    // ─── 内部 ──────────────────────────────────────────────────────────────

    /// 读设置表里的服务器数组。
    async fn load_configs(&self) -> Result<Vec<McpServerConfig>, String> {
        let raw = self.settings.get(KEY_MCP_SERVERS).await.map_err(|err| err.to_string())?;
        parse_servers(raw.as_deref())
    }

    /// 把服务器数组写回设置表；落库前已统一换成占位符。
    async fn save_configs(&self, configs: &[McpServerConfig]) -> Result<(), String> {
        let raw = serde_json::to_string(configs)
            .map_err(|err| format!("MCP 服务器列表序列化失败: {err}"))?;
        self.settings.set(KEY_MCP_SERVERS, &raw).await.map_err(|err| err.to_string())
    }

    /// 把配置里的占位符换成真实 env 值。
    async fn resolve_env(
        &self,
        config: &McpServerConfig,
    ) -> Result<HashMap<String, String>, String> {
        let mut resolved = HashMap::new();
        for (env_key, env_value) in &config.env {
            if env_value != SECRET_PLACEHOLDER {
                resolved.insert(env_key.clone(), env_value.clone());
                continue;
            }
            let secret_key = McpServerConfig::secret_key(&config.name, env_key);
            if let Some(value) =
                self.settings.get(&secret_key).await.map_err(|err| err.to_string())?
            {
                resolved.insert(env_key.clone(), value);
            }
            // 查不到真实值时宁可不传这个变量，也不把 `***` 喂给子进程。
        }
        Ok(resolved)
    }

    /// 连接一台服务器并拉取工具清单。
    async fn connect_and_discover(
        &self,
        config: &McpServerConfig,
    ) -> Result<(Connection, Vec<DiscoveredTool>), String> {
        let env = self.resolve_env(config).await?;
        let mut connection = Connection::connect(config, env).await?;
        if let Err(err) = connection.initialize().await {
            connection.shutdown().await;
            return Err(err);
        }
        match connection.list_tools().await {
            Ok(raw_tools) => {
                let tools =
                    raw_tools.iter().filter_map(|tool| discover_tool(config, tool)).collect();
                Ok((connection, tools))
            }
            Err(err) => {
                connection.shutdown().await;
                Err(err)
            }
        }
    }

    /// 刷新一台服务器；状态写入快照，错误不外抛。
    async fn refresh_one(&self, config: &McpServerConfig) {
        self.drop_live(&config.name).await;
        if !config.enabled {
            self.set_snapshot(
                &config.name,
                ServerSnapshot {
                    status: McpServerStatus::Disabled,
                    tools: Vec::new(),
                    last_error: None,
                },
                false,
            );
            return;
        }
        match self.connect_and_discover(config).await {
            Ok((connection, tools)) => {
                let count = tools.len();
                self.set_snapshot(
                    &config.name,
                    ServerSnapshot { status: McpServerStatus::Connected, tools, last_error: None },
                    false,
                );
                let mut live = self.live.lock().await;
                live.insert(config.name.clone(), LiveServer { connection });
                info!(server = %config.name, tool_count = count, "MCP 服务器已连接");
            }
            Err(err) => {
                warn!(server = %config.name, error = %err, "MCP 服务器连接失败");
                self.set_snapshot(
                    &config.name,
                    ServerSnapshot {
                        status: McpServerStatus::Error,
                        tools: Vec::new(),
                        last_error: Some(err),
                    },
                    false,
                );
            }
        }
    }

    /// 丢弃一台服务器的活连接并回收子进程。
    async fn drop_live(&self, name: &str) {
        let mut live = self.live.lock().await;
        let Some(mut server) = live.remove(name) else {
            return;
        };
        drop(live);
        server.connection.shutdown().await;
    }

    /// 整表克隆快照；克隆成本与服务器数量成正比，单用户规模可忽略。
    fn snapshot_map(&self) -> HashMap<String, ServerSnapshot> {
        let guard = self.snapshot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let read = guard.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        read.clone()
    }

    /// 写一台服务器的快照；`remove` 为真时删除条目。
    fn set_snapshot(&self, name: &str, snapshot: ServerSnapshot, remove: bool) {
        let guard = self.snapshot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut write = guard.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        if remove {
            write.remove(name);
        } else {
            write.insert(name.to_owned(), snapshot);
        }
    }

    fn status_of(&self, name: &str) -> Option<McpServerStatus> {
        let snapshots = self.snapshot_map();
        snapshots.get(name).map(|snapshot| snapshot.status)
    }

    fn last_error_of(&self, name: &str) -> Option<String> {
        let snapshots = self.snapshot_map();
        snapshots.get(name).and_then(|snapshot| snapshot.last_error.clone())
    }

    /// 拼展示态；停用的服务器不展示历史错误，避免误导。
    fn view(config: &McpServerConfig, snapshot: Option<&ServerSnapshot>) -> McpServerView {
        let (status, tool_count, last_error) = if !config.enabled {
            (McpServerStatus::Disabled, 0, None)
        } else {
            match snapshot {
                Some(snapshot) => {
                    (snapshot.status, snapshot.tools.len(), snapshot.last_error.clone())
                }
                None => (McpServerStatus::Unknown, 0, None),
            }
        };
        McpServerView {
            name: config.name.clone(),
            transport: config.transport,
            command: config.command.clone(),
            url: config.url.clone(),
            enabled: config.enabled,
            status,
            tool_count,
            last_error,
        }
    }
}

/// 把服务端返回的一条工具定义转成带前缀的内部定义。
fn discover_tool(config: &McpServerConfig, tool: &Value) -> Option<DiscoveredTool> {
    let raw_name = tool.get("name").and_then(Value::as_str)?.to_owned();
    let description = tool.get("description").and_then(Value::as_str).unwrap_or("").to_owned();
    let input_schema =
        tool.get("inputSchema").cloned().unwrap_or_else(|| json!({ "type": "object" }));
    let qualified = format!("{MCP_TOOL_PREFIX}{}{MCP_NAME_SEPARATOR}{raw_name}", config.name);
    Some(DiscoveredTool {
        definition: ToolDefinition {
            name: qualified,
            description: format!("[MCP:{}] {description}", config.name),
            input_schema,
        },
    })
}
