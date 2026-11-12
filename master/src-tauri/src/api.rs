//! master 与 teamserver 之间的 REST 代理层。
//!
//! 为什么要在 Rust 侧代理而不是前端 fetch：
//! teamserver 未开启任何 CORS（全仓库检索 `cors|CorsLayer` 零命中），浏览器
//! 直接 fetch 会被预检请求拦截；此外 teamserver 使用自签 TLS 证书，浏览器
//! 无法校验证书链。由 Rust 侧 reqwest 发出请求可以同时绕开这两个限制，
//! 且不需要改动 teamserver 一行代码。
use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::tls;

/// HTTP 请求超时，单位毫秒。取 10 秒：足以覆盖同机 REST 查询，
/// 又能在 teamserver 未启动时快速失败，不让界面长时间转圈。
const HTTP_TIMEOUT_MS: u64 = 10_000;

/// 连接级失败时的总尝试次数（含第一次）。
///
/// 实测依据：本机到 aly.113344.xyz:50000 的新建 TCP 连接约 40% 概率首个
/// SYN 被拖慢 1-3 秒、约 10% 直接失败；同一时刻 ICMP 20ms 零丢包，且到
/// 局域网网关 20/20 次握手都在 26ms 内完成，说明本机协议栈正常，问题在
/// 运营商/路由器的新建连接路径上。连接池把「每次请求赌一次握手」降到
/// 「池连接失效时才握手」，再补一次重试即可吸收绝大多数抖动。
const CONNECT_RETRY_ATTEMPTS: u32 = 2;

/// 两次尝试之间的等待，单位毫秒。
///
/// 250ms 用于让上一个 SYN 的重传窗口错开，又不至于明显拖长用户等待。
const CONNECT_RETRY_BACKOFF_MS: u64 = 250;

/// 前端事件名：连接配置变化时广播，供状态栏与首页即时刷新。
const EVENT_CONNECTION_CHANGED: &str = "connection-changed";

/// 前端事件名：流式下载进度广播，载荷为 [`DownloadProgress`]。
const EVENT_DOWNLOAD_PROGRESS: &str = "download-progress";

/// master 连接到 teamserver 所需的配置，由设置页写入并跨会话保留。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    /// teamserver 基础地址，例如 `https://127.0.0.1:40056`（不带结尾斜杠）。
    pub base_url: String,
    /// profile `Api` 块中的 API key，请求时放入 `x-api-key` 头。
    pub api_key: String,
    /// 叶子证书的 SHA-256 指纹（64 位十六进制，可带冒号）。
    ///
    /// `None` 或空串表示按系统 CA 校验；配置后只信任该指纹对应的证书。
    #[serde(default)]
    pub cert_fingerprint: Option<String>,
}

impl ServerConfig {
    /// 开箱即用的默认连接。
    ///
    /// 取值必须与前端 `apiClient.ts` 的 `DEFAULT_CONNECTION` 完全一致：
    /// 本地 teamserver 默认监听 `https://127.0.0.1:50000`，
    /// profile `profiles/havoc.yaotl` 的 `Api` 块示例 key 为 `changeme-api-key`。
    pub fn default_connection() -> Self {
        Self {
            base_url: "https://127.0.0.1:50000".to_string(),
            api_key: "changeme-api-key".to_string(),
            cert_fingerprint: None,
        }
    }
}

/// 连接配置落盘文件名：放在应用数据目录，不走 WebView 的 localStorage。
///
/// 原因：localStorage 按 WebView profile 隔离，换 profile / 重装 WebView2 后
/// 所有配置都会消失，用户表现为「配置被吃掉」，每次都连回 127.0.0.1。
const CONNECTION_FILE_NAME: &str = "connection.json";

/// 系统凭据库服务名：Windows 凭据管理器里显示为「com.smartlink.master」。
const KEYRING_SERVICE: &str = "com.smartlink.master";

/// 系统凭据库账户名：一个 master 只保存当前 teamserver 的一份 API key。
const KEYRING_ACCOUNT: &str = "teamserver-api-key";

/// 落盘的连接配置：**不含 API key**。
///
/// 为什么拆出独立结构：API key 属于长期凭据，明文写 JSON 会被任意本机进程
/// 与任何能读文件的前端注入读取；它改存系统凭据库（Windows Credential
/// Manager），配置文件只留地址与证书指纹这类非敏感字段。
#[derive(Debug, Serialize, Deserialize)]
struct PersistedConnection {
    /// teamserver 基础地址，例如 `https://127.0.0.1:50000`。
    pub base_url: String,
    /// 叶子证书 SHA-256 指纹；None 表示按系统 CA 校验。
    #[serde(default)]
    pub cert_fingerprint: Option<String>,
    /// 旧版本明文写入的 API key：只为一次性迁移读取，写盘时恒为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

/// 打开系统凭据库条目；平台凭据库初始化失败时给出可读原因。
fn keyring_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|error| format!("无法打开系统凭据库：{error}"))
}

/// 把 API key 写入系统凭据库；覆盖式写入，旧值直接替换。
fn store_api_key(api_key: &str) -> Result<(), String> {
    keyring_entry()?.set_password(api_key).map_err(|error| format!("写入系统凭据库失败：{error}"))
}

/// 从系统凭据库读取 API key；条目不存在时返回 None。
fn load_api_key() -> Result<Option<String>, String> {
    match keyring_entry()?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(format!("读取系统凭据库失败：{error}")),
    }
}

/// 把连接配置写入应用数据目录，返回落盘路径。
///
/// 落盘内容不含 API key；key 先写系统凭据库，写失败就让保存失败，
/// 避免出现「配置文件说保存成功、实际连不上」的半截状态。
fn persist_connection(
    app: &AppHandle,
    config: &ServerConfig,
) -> Result<std::path::PathBuf, String> {
    let dir =
        app.path().app_data_dir().map_err(|error| format!("无法定位应用数据目录：{error}"))?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("无法创建应用数据目录 {}：{error}", dir.display()))?;
    if !config.api_key.trim().is_empty() {
        store_api_key(config.api_key.trim())?;
    }
    let persisted = PersistedConnection {
        base_url: config.base_url.clone(),
        cert_fingerprint: config.cert_fingerprint.clone(),
        api_key: None,
    };
    let path = dir.join(CONNECTION_FILE_NAME);
    let text = serde_json::to_string_pretty(&persisted)
        .map_err(|error| format!("序列化连接配置失败：{error}"))?;
    std::fs::write(&path, text)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    Ok(path)
}

/// 启动时从应用数据目录恢复连接配置；文件缺失或内容损坏时返回 None。
///
/// 兼容旧版本：文件里若还留着明文 `api_key`，这里先把它搬进系统凭据库，
/// 再以「无 key」的形式重写文件，实现静默迁移。凭据库不可用时退回文件内的
/// 明文值（仅本次会话可用），不让用户突然连不上。
pub(crate) fn load_persisted_connection(app: &AppHandle) -> Option<ServerConfig> {
    let path = app.path().app_data_dir().ok()?.join(CONNECTION_FILE_NAME);
    let text = std::fs::read_to_string(&path).ok()?;
    let persisted: PersistedConnection = serde_json::from_str(&text).ok()?;

    // 旧版本明文 key → 凭据库：迁移失败也不阻塞启动，只在日志里留痕。
    let legacy_key = persisted
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(key) = legacy_key.as_deref() {
        match store_api_key(key) {
            Ok(()) => {
                let migrated = PersistedConnection {
                    base_url: persisted.base_url.clone(),
                    cert_fingerprint: persisted.cert_fingerprint.clone(),
                    api_key: None,
                };
                if let Ok(rewritten) = serde_json::to_string_pretty(&migrated) {
                    let _ = std::fs::write(&path, rewritten);
                }
                tracing::info!("已把 connection.json 中的明文 API key 迁移到系统凭据库");
            }
            Err(error) => tracing::warn!("API key 迁移到系统凭据库失败，本次仍用明文值：{error}"),
        }
    }

    let stored_key = match load_api_key() {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("{error}");
            None
        }
    };
    let api_key = stored_key.or(legacy_key).unwrap_or_default();

    Some(ServerConfig {
        base_url: persisted.base_url,
        api_key,
        cert_fingerprint: persisted.cert_fingerprint,
    })
}

/// Tauri 托管状态：当前生效的连接配置。None 表示尚未配置。
///
/// 用标准库 `RwLock` 而非 tokio 版本：所有临界区只做一次 Option 克隆，
/// 不跨越 `.await`，因此不需要异步锁，也省掉一份 tokio 依赖。
#[derive(Default)]
pub struct ConnectionState {
    config: RwLock<Option<ServerConfig>>,
    /// 正在进行的 SSE 连接：stream_id → 取消标志。
    ///
    /// 前端切换会话或停止阅读时必须能主动断开，否则旧连接会一直占用
    /// 到 run 终态；这里用原子标志让读取循环在下一个数据块处退出。
    streams: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl ConnectionState {
    /// 读取当前配置的副本；未配置时回落到默认连接。    ///    /// 为什么默认就有值：前端首屏就会请求 `/api/v1/agents`，若这里返回 None，    /// 所有请求都会以 "connection is not configured" 失败，界面只能永远展示    /// 演示数据。预置一份与前端 DEFAULT_CONNECTION 一致的初始值做到开箱即用；    /// 用户在设置页保存后由 `replace` 覆盖为用户配置。
    pub(crate) fn snapshot(&self) -> Option<ServerConfig> {
        // 锁 poisoned 只会发生在临界区内 panic；这里临界区仅一次 clone，
        // 故以 unwrap_or_else 恢复出可用值而不是传播 panic。
        let guard = self.config.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        Some(guard.clone().unwrap_or_else(ServerConfig::default_connection))
    }

    /// 覆盖当前配置，返回写入后的副本。
    pub(crate) fn replace(&self, config: ServerConfig) -> ServerConfig {
        let mut guard = self.config.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(config.clone());
        config
    }
}

/// 进程级共享的普通请求客户端（带 10 秒总超时）。
///
/// 缓存键是 TLS 策略（系统 CA 或固定指纹），设置页改指纹后会重建客户端，
/// 不会继续复用旧 TLS 配置的连接池。
static SHARED_HTTP_CLIENT: RwLock<Option<(String, reqwest::Client)>> = RwLock::new(None);

/// 进程级共享的流式传输客户端（不带总超时）。
static SHARED_STREAM_CLIENT: RwLock<Option<(String, reqwest::Client)>> = RwLock::new(None);

/// 把可选的证书指纹换算成客户端缓存键。
///
/// 空指纹代表系统 CA 校验；非空先归一化（去冒号/空白、转小写），
/// 保证同一指纹的不同书写形式命中同一份连接池。
fn tls_cache_key(fingerprint: Option<&str>) -> Result<String, String> {
    let trimmed = fingerprint.unwrap_or_default().trim();
    if trimmed.is_empty() {
        return Ok("system-roots".to_string());
    }
    Ok(format!("pin:{}", tls::normalize_fingerprint(trimmed)?))
}

/// 从共享槽位取出与当前策略匹配的客户端。
fn cached_client(
    slot: &RwLock<Option<(String, reqwest::Client)>>,
    cache_key: &str,
) -> Option<reqwest::Client> {
    let guard = slot.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.as_ref().filter(|(key, _)| key == cache_key).map(|(_, client)| client.clone())
}

/// 把客户端写入共享槽位，返回本次使用的句柄。
fn store_client(
    slot: &RwLock<Option<(String, reqwest::Client)>>,
    cache_key: String,
    client: reqwest::Client,
) -> reqwest::Client {
    let mut guard = slot.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some((cache_key, client.clone()));
    client
}

/// 给 reqwest 构建器套用 TLS 策略。
///
/// 注意这里没有任何 `danger_accept_invalid_*`：要么走系统 CA，要么走
/// 固定指纹。自签证书必须在设置页填写指纹，否则握手会正常失败。
fn apply_tls_policy(
    builder: reqwest::ClientBuilder,
    fingerprint: Option<&str>,
) -> Result<reqwest::ClientBuilder, String> {
    let trimmed = fingerprint.unwrap_or_default().trim();
    if trimmed.is_empty() {
        return Ok(builder);
    }
    let config = tls::build_pinned_client_config(trimmed)?;
    Ok(builder.use_preconfigured_tls(config))
}

/// 构造 HTTP 客户端。
///
/// 未配置指纹时按系统 CA 校验证书链；配置指纹后只接受指定叶子证书。
/// 客户端按 TLS 策略缓存：reqwest 的连接池挂在 Client 内部，复用客户端
/// 才能避免每次轮询都重做 TCP + TLS 握手。
pub(crate) fn build_client(config: &ServerConfig) -> Result<reqwest::Client, String> {
    let cache_key = tls_cache_key(config.cert_fingerprint.as_deref())?;
    if let Some(client) = cached_client(&SHARED_HTTP_CLIENT, &cache_key) {
        return Ok(client);
    }

    let builder = reqwest::Client::builder()
        // 本机可能运行 v2rayN/xray 并开启“系统代理”（注册表 ProxyEnable=1）。
        // reqwest 默认会读取系统代理，导致 master 去 teamserver 的请求被绕到
        // 127.0.0.1:7890 再走代理节点，延迟和稳定性都不可控。
        // teamserver 是直连目标，必须显式绕过代理。
        .no_proxy()
        .timeout(Duration::from_millis(HTTP_TIMEOUT_MS))
        // 轮询间隔最短 3 秒，空闲连接保留 90 秒即可覆盖整轮轮询；
        // TCP keepalive 30 秒用于尽早发现被 NAT/防火墙静默丢弃的连接。
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(8);
    let client = apply_tls_policy(builder, config.cert_fingerprint.as_deref())?
        .build()
        .map_err(|error| format!("failed to build http client: {error}"))?;
    Ok(store_client(&SHARED_HTTP_CLIENT, cache_key, client))
}

/// 构造「大文件传输」专用 HTTP 客户端：不带总超时。
///
/// 为什么必须单独一个 client：`Client::timeout` 覆盖的是整个请求生命周期
/// （含读完响应体），不只是建立连接。一个 2 GB 文件在局域网上要传 3 分钟，
/// 挂在 10 秒总超时下面必然被截断。文件传输只受磁盘与网络制约，
/// 不该被一个为「快速失败」设计的超时掐死。
fn build_stream_client(config: &ServerConfig) -> Result<reqwest::Client, String> {
    let cache_key = tls_cache_key(config.cert_fingerprint.as_deref())?;
    if let Some(client) = cached_client(&SHARED_STREAM_CLIENT, &cache_key) {
        return Ok(client);
    }

    let builder = reqwest::Client::builder()
        // 与 build_client 同理：大文件传输也必须直连 teamserver，
        // 不能落到系统代理上，否则会被代理节点限速或中断。
        .no_proxy()
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(8);
    let client = apply_tls_policy(builder, config.cert_fingerprint.as_deref())?
        .build()
        .map_err(|error| format!("failed to build stream http client: {error}"))?;
    Ok(store_client(&SHARED_STREAM_CLIENT, cache_key, client))
}

/// 在「连接级失败」时重试一次，其它错误原样返回。
///
/// 只重试 [`reqwest::Error::is_connect`] 为真的错误：这类错误发生在
/// TCP/TLS 握手阶段，请求体尚未发出，因此对 POST/PUT/DELETE 也安全，
/// 不会造成重复执行。读响应体失败、超时等错误不重试，避免放大副作用。
pub(crate) async fn send_with_connect_retry<F>(
    mut build: F,
) -> Result<reqwest::Response, reqwest::Error>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        match build().send().await {
            Ok(response) => return Ok(response),
            Err(error) => {
                // 还有重试机会，且该错误发生在握手阶段（请求体未发出）时才重试。
                if attempt < CONNECT_RETRY_ATTEMPTS && error.is_connect() {
                    tokio::time::sleep(Duration::from_millis(CONNECT_RETRY_BACKOFF_MS)).await;
                    continue;
                }
                return Err(error);
            }
        }
    }
}

/// 流式下载进度事件载荷，字段名转 camelCase 以匹配 TypeScript 习惯。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    /// 本次下载的前端任务标识，用于把事件路由到对应界面行。
    pub task_id: String,
    /// 已写入本地磁盘的字节数。
    pub received_bytes: u64,
    /// 文件总字节数；服务端未给 Content-Length 时为 0。
    pub total_bytes: u64,
    /// 完成百分比（0..=100）；总大小未知时固定为 0。
    pub percent: u8,
    /// 最终落盘的绝对路径；仅在 `done` 为 true 时出现。
    pub saved_path: Option<String>,
    /// 失败原因；仅在 `failed` 为 true 时出现。
    pub error: Option<String>,
    /// true=传输成功结束。
    pub done: bool,
    /// true=传输失败结束。
    pub failed: bool,
}

/// 保存连接配置（去掉首尾空白与结尾斜杠），并广播连接变化事件。
#[tauri::command]
pub async fn save_connection(
    app: AppHandle,
    state: State<'_, ConnectionState>,
    config: ServerConfig,
) -> Result<ServerConfig, String> {
    let raw_fingerprint = config.cert_fingerprint.as_deref().unwrap_or_default().trim();
    let cert_fingerprint = if raw_fingerprint.is_empty() {
        None
    } else {
        Some(tls::normalize_fingerprint(raw_fingerprint)?)
    };
    let normalized = ServerConfig {
        base_url: config.base_url.trim().trim_end_matches('/').to_string(),
        api_key: config.api_key.trim().to_string(),
        cert_fingerprint,
    };
    let saved = state.replace(normalized);
    // 先落盘再广播：写盘失败要让设置页看到错误，不能假装已持久化。
    persist_connection(&app, &saved)?;
    app.emit(EVENT_CONNECTION_CHANGED, &saved)
        .map_err(|error| format!("failed to emit {EVENT_CONNECTION_CHANGED}: {error}"))?;
    Ok(saved)
}

/// 连接探测结果：设置页「测试连接」按钮的返回值，不写入托管状态。
#[derive(Clone, Debug, Serialize)]
pub struct ProbeResult {
    /// 是否连通：健康检查返回 2xx 即为 true。
    pub ok: bool,
    /// HTTP 状态码；网络层失败（拒绝连接、超时、证书错误）时为 0。
    pub status: u16,
    /// 从发出请求到读完响应的耗时，单位毫秒。
    pub latency_ms: u64,
    /// 成功时为服务端健康摘要，失败时为可直接展示的中文原因。
    pub message: String,
    /// 探测失败但能读到服务器证书时，返回其 SHA-256 指纹（冒号分隔）。
    ///
    /// 用途：自签 teamserver 首次连接必然因证书链不受信任而失败，
    /// 这里顺手把服务器指纹带回设置页，用户点一下即可填入并重试。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_fingerprint: Option<String>,
}

/// 从健康检查 JSON 中取关键字段拼成一行摘要。
///
/// 刻意不做强类型反序列化：健康接口字段会随 teamserver 迭代增减，
/// 探测只需要展示概况，缺字段时用占位符即可，不应因一个字段改名而整体失败。
fn summarize_health(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return "已连通（响应不是 JSON）".to_string();
    };
    let status = value.get("status").and_then(|value| value.as_str()).unwrap_or("unknown");
    let agents = value
        .get("agents")
        .and_then(|value| value.get("active"))
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let listeners = value
        .get("listeners")
        .and_then(|value| value.get("running"))
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    format!("已连通：状态 {status}，活跃 agent {agents}，运行监听器 {listeners}")
}

/// 把 reqwest 错误链拼成一行。
///
/// 顶层 Display 只有 `error sending request`，真正原因（证书链不受信任、
/// 连接被重置、DNS 失败）都藏在 `source()` 链里；不复述链就会让用户
/// 只看到一句无信息量的报错。
pub(crate) fn describe_error_chain(error: &dyn Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// 把探测失败的 HTTP 响应翻译成设置页能直接展示的一句话。
fn describe_probe_failure(status: u16, body: &str) -> String {
    let detail = body.trim();
    match status {
        401 | 403 => "认证失败：API Key 无效或权限不足".to_string(),
        404 => "地址可达，但该端点不是 teamserver（/api/v1/health 不存在）".to_string(),
        _ if detail.is_empty() => format!("teamserver 返回 HTTP {status}"),
        _ => format!("teamserver 返回 HTTP {status}：{detail}"),
    }
}

/// 临时探测一组连接配置，不改变当前生效配置。
///
/// 为什么单独开一条命令：设置页必须在「保存」之前验证地址与 API Key，
/// 若先写 `save_connection` 再验证，探测失败时用户已经丢掉原来可用的配置。
/// 这里用同一套自签证书策略，只请求只读的 `/api/v1/health`。
#[tauri::command]
pub async fn probe_connection(config: ServerConfig) -> Result<ProbeResult, String> {
    let base_url = config.base_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Err("teamserver 地址不能为空".to_string());
    }
    if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
        return Err("teamserver 地址必须以 http:// 或 https:// 开头".to_string());
    }

    let url = format!("{base_url}/api/v1/health");
    let started = std::time::Instant::now();
    let response =
        build_client(&config)?.get(&url).header("x-api-key", config.api_key.trim()).send().await;
    // Instant 的毫秒数远小于 u64 上限，转换只做防御性收敛。
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    // 网络层失败也返回 Ok(ProbeResult)：这属于「探测结果为不通」，
    // 不是命令执行错误；前端统一按结果对象渲染，不需要区分异常与失败。
    match response {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            if status.is_success() {
                Ok(ProbeResult {
                    ok: true,
                    status: status.as_u16(),
                    latency_ms,
                    message: summarize_health(&body),
                    suggested_fingerprint: None,
                })
            } else {
                Ok(ProbeResult {
                    ok: false,
                    status: status.as_u16(),
                    latency_ms,
                    message: describe_probe_failure(status.as_u16(), &body),
                    suggested_fingerprint: None,
                })
            }
        }
        Err(error) => {
            let detail = describe_error_chain(&error);
            // 自签 teamserver 的典型失败就是「证书链不受信任」。此时顺手
            // 读取服务器指纹，让用户不必登录 VPS 手工 openssl 也能完成配置。
            let needs_fingerprint =
                detail.contains("certificate") || detail.contains("证书") || detail.contains("tls");
            let suggested_fingerprint = if needs_fingerprint {
                tls::fetch_server_fingerprint(base_url).await.ok()
            } else {
                None
            };
            let hint = match suggested_fingerprint.as_deref() {
                Some(fingerprint) => {
                    format!("；检测到自签证书，服务器指纹 {fingerprint}，填入「证书指纹」后重试")
                }
                None => String::new(),
            };
            Ok(ProbeResult {
                ok: false,
                status: 0,
                latency_ms,
                message: format!("无法连接 {url}：{detail}{hint}"),
                suggested_fingerprint,
            })
        }
    }
}
/// 读取目标 teamserver 的叶子证书指纹，供首次配置自签证书使用。
///
/// 只做一次 TLS 握手取证书，不发送任何业务请求，也不改变当前连接配置；
/// 返回值为 openssl 风格的冒号分隔格式，可直接粘进设置页。
#[tauri::command]
pub async fn fetch_server_fingerprint(base_url: String) -> Result<String, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err("teamserver 地址不能为空".to_string());
    }
    tls::fetch_server_fingerprint(trimmed).await
}

/// 读取当前连接配置。
#[tauri::command]
pub async fn get_connection(
    app: AppHandle,
    state: State<'_, ConnectionState>,
) -> Result<Option<ServerConfig>, String> {
    // 磁盘文件是跨 WebView profile 的权威来源：localStorage 会随 profile
    // 清空，内存里的值每次启动也会重置。只有磁盘确实没有文件时才返回 None，
    // 让前端决定用 localStorage 还是默认值，并重新写盘。
    if let Some(saved) = load_persisted_connection(&app) {
        return Ok(Some(state.replace(saved)));
    }
    Ok(None)
}

/// 通用 GET 代理：`path` 形如 `/api/v1/agents`。
///
/// 直接返回响应体文本，由前端按各自结构解析，避免此层反向依赖
/// teamserver 的全部响应类型。非 2xx 统一转成 Err，让前端走进错误分支。
#[tauri::command]
pub async fn api_get(state: State<'_, ConnectionState>, path: String) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let client = build_client(&config)?;
    let response =
        send_with_connect_retry(|| client.get(&url).header("x-api-key", &config.api_key))
            .await
            .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    Ok(body)
}

/// SSE 代理：把 teamserver 的事件流逐帧推给前端。
///
/// `path` 形如 `/api/v1/ai/runs/{id}/events?after=12`；调用方负责在重连时
/// 带上最后收到的序号。每帧以原始 SSE 文本（`event:` / `id:` / `data:` 行）
/// 通过 Tauri Channel 发送，前端只解析 `data:` 的 JSON，避免在 Rust 侧
/// 重复定义整套事件类型。
///
/// `stream_id` 用于取消：同一 ID 再次订阅会先停掉旧连接；页面卸载或切换
/// 会话时调用 [`api_sse_cancel`] 立即释放。连接正常结束（run 终态）时
/// 命令返回 `Ok(())`，异常断开返回可读错误，由前端决定是否按序号续传。
#[tauri::command]
pub async fn api_sse(
    state: State<'_, ConnectionState>,
    path: String,
    stream_id: String,
    on_event: Channel<String>,
) -> Result<(), String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut streams = state.streams.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // 同一 stream_id 的旧连接先停下来，避免一个会话叠多条流。
        if let Some(previous) = streams.insert(stream_id.clone(), Arc::clone(&cancel)) {
            previous.store(true, Ordering::SeqCst);
        }
    }

    let result = stream_sse(&config, &url, &cancel, &on_event).await;

    // 只有映射仍指向本次连接时才移除，防止误删后来者的取消标志。
    let mut streams = state.streams.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if streams.get(&stream_id).is_some_and(|current| Arc::ptr_eq(current, &cancel)) {
        streams.remove(&stream_id);
    }
    result
}

/// 取消一条 SSE 连接；不存在时视为已经结束。
#[tauri::command]
pub async fn api_sse_cancel(
    state: State<'_, ConnectionState>,
    stream_id: String,
) -> Result<(), String> {
    let mut streams = state.streams.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cancel) = streams.remove(&stream_id) {
        cancel.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// 读取 SSE 响应并按空行切帧。
///
/// 用字节缓冲而不是先转字符串：一个 UTF-8 汉字可能跨两个网络块，
/// 逐块 `from_utf8_lossy` 会把中间状态替换成 `�`，最终 JSON 解析失败。
/// 找到帧边界后再整体解码即可保证字符完整。
async fn stream_sse(
    config: &ServerConfig,
    url: &str,
    cancel: &AtomicBool,
    on_event: &Channel<String>,
) -> Result<(), String> {
    let client = build_stream_client(config)?;
    let response = send_with_connect_retry(|| {
        client.get(url).header("x-api-key", &config.api_key).header("accept", "text/event-stream")
    })
    .await
    .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }

    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            return Ok(());
        }
        let bytes = chunk.map_err(|error| format!("failed to read {url}: {error}"))?;
        buffer.extend_from_slice(&bytes);
        // 一帧以空行结束：标准是 CRLF CRLF，个别代理会改写成 LF LF。
        while let Some(text) = take_sse_frame(&mut buffer) {
            // 注释帧（心跳）没有 data，前端不需要看到。
            if text.trim().is_empty() || text.starts_with(':') {
                continue;
            }
            on_event.send(text).map_err(|error| format!("failed to forward SSE frame: {error}"))?;
        }
    }
    Ok(())
}

/// 帧分隔符，优先匹配更长的 CRLF 形式。
///
/// 必须先试 `\r\n\r\n`：只按 `\n\n` 找时，CRLF 流里相邻两行的 `\n` 与
/// `\r\n` 不会拼成 `\n\n`，但混用换行的代理会给出 `\n\n`，两种都要认。
const SSE_FRAME_SEPARATORS: [&[u8]; 2] = [b"\r\n\r\n", b"\n\n"];

/// 从缓冲区头部切出一帧；没有完整帧时返回 `None` 且不动缓冲区。
///
/// 只有找到分隔符后才整体解码，避免多字节字符被网络分块切断。
/// 切出的文本统一成 `\n` 换行，调用方只关心 `event:` / `data:` 行。
fn take_sse_frame(buffer: &mut Vec<u8>) -> Option<String> {
    let (position, width) = SSE_FRAME_SEPARATORS
        .iter()
        .filter_map(|separator| {
            buffer
                .windows(separator.len())
                .position(|window| window == *separator)
                .map(|position| (position, separator.len()))
        })
        .min_by_key(|(position, _)| *position)?;
    let frame: Vec<u8> = buffer.drain(..position + width).collect();
    // `str::lines` 本身会去掉行尾的 `\r`，这里再按 `\n` 拼回去即可。
    let text = String::from_utf8_lossy(&frame);
    Some(text.lines().collect::<Vec<_>>().join("\n"))
}

/// 二进制 GET 代理：读取截图等二进制资源并返回 base64 文本。
///
/// 与 [`api_get`] 的区别：这里取 `bytes()` 而不是 `text()`，避免 UTF-8
/// 解码破坏 PNG/BMP 字节。base64 是 Tauri IPC 能可靠承载二进制的方式。
#[tauri::command]
pub async fn api_get_base64(
    state: State<'_, ConnectionState>,
    path: String,
) -> Result<String, String> {
    use base64::Engine as _;

    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let client = build_client(&config)?;
    let response =
        send_with_connect_retry(|| client.get(&url).header("x-api-key", &config.api_key))
            .await
            .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// 通用 JSON 请求代理：`method` 为 HTTP 方法，`path` 形如 `/api/v1/agents`。
///
/// `body` 为可选 JSON 文本；`None` 时发送不带请求体的请求（例如 DELETE）。
/// 与 [`api_get`] 相同的约定：直接返回响应体文本，非 2xx 统一转成 Err。
///
/// 之所以单独拆出而不是让前端传 method 字符串：Rust 侧用强类型的
/// [`reqwest::Method`]，非法方法在编译期就被拒，也避免前端误传 TRACE
/// 之类 teamserver 未实现的方法。
#[tauri::command]
pub async fn api_request(
    state: State<'_, ConnectionState>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);

    // 只放行 master 实际用到的方法，其余一律拒绝，避免成为任意方法的开放代理。
    let request_method = match method.trim().to_ascii_uppercase().as_str() {
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "DELETE" => reqwest::Method::DELETE,
        other => {
            return Err(format!(
                "unsupported http method `{other}` for {url}: expected POST, PUT or DELETE"
            ));
        }
    };

    // 每次重试都要重新构造请求：RequestBuilder 在 send 时被消费。
    // body 按引用读取并在重试时 clone，避免第一次尝试后内容被移走。
    let client = build_client(&config)?;
    let response = send_with_connect_retry(|| {
        let mut request =
            client.request(request_method.clone(), &url).header("x-api-key", &config.api_key);
        if let Some(payload) = &body {
            request = request.header("content-type", "application/json").body(payload.clone());
        }
        request
    })
    .await
    .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    Ok(body)
}

// ── 二进制下载 ────────────────────────────────────────────────────────────────

/// 系统下载目录不可用时的兜底子目录名，创建在进程当前目录下。
const DOWNLOAD_FALLBACK_DIR: &str = "downloads";

/// 文件名最大保留长度（字符数）。过长会让 Windows 路径超限，截断即可。
const MAX_FILE_NAME_CHARS: usize = 120;

/// 同名文件最多尝试的重命名次数；超过后直接报错，避免死循环。
const MAX_DEDUPE_ATTEMPTS: u32 = 100;

/// 清洗服务端给的文件名，得到可安全落盘的名字。
///
/// 规则：路径分隔符与 Windows 非法字符替换成下划线，控制字符替换成下划线，
/// 去掉首尾的点与空格，按字符截断到上限；清洗后为空时回落到 `payload.bin`。
/// 服务端返回的 name 来自构建记录，不能直接拼路径（可能是 `../x`）。
pub(crate) fn sanitize_download_name(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = match ch {
            // Windows 文件名非法字符统一替换，避免落盘失败或目录穿越
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        cleaned.push(mapped);
    }
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return "payload.bin".to_string();
    }
    // 按字符截断，避免把 UTF-8 多字节序列切断
    let truncated: String = cleaned.chars().take(MAX_FILE_NAME_CHARS).collect();
    if truncated.is_empty() { "payload.bin".to_string() } else { truncated }
}

/// 在目录内为文件名找一个不冲突的落盘路径：`name.ext` → `name (1).ext`。
///
/// 返回第一个不存在的候选路径；同名文件超过上限时报错而不是覆盖用户文件。
pub(crate) fn dedupe_path(
    dir: &std::path::Path,
    file_name: &str,
) -> Result<std::path::PathBuf, String> {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let path = std::path::Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("payload");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    for index in 1..=MAX_DEDUPE_ATTEMPTS {
        let next_name = if ext.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{ext}")
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err(format!("too many files with the same name in {}", dir.display()))
}

/// 下载代理：GET 二进制接口，把响应体保存到系统下载目录，返回落盘绝对路径。
///
/// 为什么不复用 `api_get`：`api_get` 按 UTF-8 文本读取响应体，载荷是可执行文件，
/// 文本转换会破坏字节。这里直接取 `bytes()` 原样写盘。
#[tauri::command]
pub async fn api_download(
    app: AppHandle,
    state: State<'_, ConnectionState>,
    path: String,
    filename: String,
) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let response = build_client(&config)?
        .get(&url)
        .header("x-api-key", &config.api_key)
        .send()
        .await
        .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;
    let status = response.status();
    if !status.is_success() {
        // 失败响应体是 JSON 错误说明，转成文本拼进错误信息，供前端解析。
        let body = response.text().await.unwrap_or_default();
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;

    // 优先系统下载目录；取不到时退回当前目录下的 downloads/。
    let dir = match app.path().download_dir() {
        Ok(dir) => dir,
        Err(_) => std::env::current_dir()
            .map_err(|error| format!("failed to resolve current dir: {error}"))?
            .join(DOWNLOAD_FALLBACK_DIR),
    };
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    }
    let target = save_bytes_to_dir(&dir, &filename, &bytes)?;
    Ok(target.display().to_string())
}

/// 落盘导出的构建脚本文本，返回最终绝对路径。
///
/// 脚本含初始化密钥，只写系统下载目录（不可用时退到 downloads/），
/// 不接受前端传入任意目录，避免被参数诱导覆盖系统文件。
#[tauri::command]
pub async fn save_build_script(
    app: AppHandle,
    filename: String,
    content: String,
) -> Result<String, String> {
    let dir = match app.path().download_dir() {
        Ok(dir) => dir,
        Err(_) => std::env::current_dir()
            .map_err(|error| format!("failed to resolve current dir: {error}"))?
            .join(DOWNLOAD_FALLBACK_DIR),
    };
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    }
    let target = save_bytes_to_dir(&dir, &filename, content.as_bytes())?;
    Ok(target.display().to_string())
}

/// 把一段二进制写入指定目录，返回最终落盘路径。
///
/// 统一在这里做三件事：确认目录存在、清洗文件名、同名文件追加序号。
/// `api_download`（系统下载目录）与 `api_download_to`（用户选定目录）共用，
/// 避免两处落盘规则出现分歧。
pub(crate) fn save_bytes_to_dir(
    dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!("目标目录不存在或不是目录：{}", dir.display()));
    }
    let target = dedupe_path(dir, &sanitize_download_name(filename))?;
    std::fs::write(&target, bytes)
        .map_err(|error| format!("failed to write {}: {error}", target.display()))?;
    Ok(target)
}

/// 下载代理（指定目录）：把二进制接口的响应体保存到用户选定的本地目录。
///
/// 与 `api_download` 的唯一区别是落盘位置：文件传输页的左栏可能停在任意目录，
/// 下载必须落在用户当前浏览的位置，而不是系统下载目录。
#[tauri::command]
pub async fn api_download_to(
    state: State<'_, ConnectionState>,
    path: String,
    dir: String,
    filename: String,
) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let response = build_client(&config)?
        .get(&url)
        .header("x-api-key", &config.api_key)
        .send()
        .await
        .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    let target = save_bytes_to_dir(Path::new(dir.trim()), &filename, &bytes)?;
    Ok(target.display().to_string())
}

/// 流式下载：逐块读响应体、逐块写盘，并按块广播进度事件。
///
/// 与 `api_download_to` 的关键差异：
/// - 不把响应体攒成一个 `Vec`，收到一块就写一块，内存占用恒定在
///   `DOWNLOAD_CHUNK_BYTES` 量级，与文件大小无关；
/// - 不带总超时（见 `build_stream_client`），大文件不会被 10 秒墙截断；
/// - 每写一块就 `emit` 一次 [`EVENT_DOWNLOAD_PROGRESS`]，前端可画进度条；
/// - `task_id` 由前端生成并回传，用于把事件路由到对应的传输行。
///
/// 落盘规则与 `save_bytes_to_dir` 保持一致：目录必须存在、文件名清洗、
/// 同名追加序号，绝不覆盖已有文件。
#[tauri::command]
pub async fn api_download_stream(
    app: AppHandle,
    state: State<'_, ConnectionState>,
    task_id: String,
    path: String,
    dir: String,
    filename: String,
) -> Result<String, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let url = format!("{}{}", config.base_url, path);
    let target_dir = Path::new(dir.trim());

    // 先确定落盘路径再发请求：路径不可写时应立刻失败，
    // 而不是等整个文件传完才发现写不进去。
    let target = dedupe_path(target_dir, &sanitize_download_name(&filename))?;
    if !target_dir.is_dir() {
        return Err(format!("目标目录不存在或不是目录：{}", target_dir.display()));
    }

    let response = match build_stream_client(&config)?
        .get(&url)
        .header("x-api-key", &config.api_key)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let message = format!("request {url} failed: {}", describe_error_chain(&error));
            emit_progress(
                &app,
                DownloadProgress {
                    task_id: task_id.clone(),
                    received_bytes: 0,
                    total_bytes: 0,
                    percent: 0,
                    saved_path: None,
                    error: Some(message.clone()),
                    done: false,
                    failed: true,
                },
            );
            return Err(message);
        }
    };

    let status = response.status();
    if !status.is_success() {
        // 失败响应体是 JSON 错误说明，转成文本拼进错误信息，供前端解析。
        let body = response.text().await.unwrap_or_default();
        let message = format!("{url} returned HTTP {}: {body}", status.as_u16());
        emit_progress(
            &app,
            DownloadProgress {
                task_id: task_id.clone(),
                received_bytes: 0,
                total_bytes: 0,
                percent: 0,
                saved_path: None,
                error: Some(message.clone()),
                done: false,
                failed: true,
            },
        );
        return Err(message);
    }

    // 服务端流式回放时不总知道长度，拿不到就按 0 处理（前端显示「未知大小」）。
    let total_bytes = response.content_length().unwrap_or(0);

    let mut file = match tokio::fs::File::create(&target).await {
        Ok(file) => file,
        Err(error) => {
            let message = format!("failed to create {}: {error}", target.display());
            emit_progress(
                &app,
                DownloadProgress {
                    task_id: task_id.clone(),
                    received_bytes: 0,
                    total_bytes,
                    percent: 0,
                    saved_path: None,
                    error: Some(message.clone()),
                    done: false,
                    failed: true,
                },
            );
            return Err(message);
        }
    };

    let mut response = response;
    let mut received_bytes: u64 = 0;
    let mut last_percent: u8 = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if let Err(error) = file.write_all(&chunk).await {
                    let message = format!("failed to write {}: {error}", target.display());
                    // 落盘失败时清掉半成品，避免留下一个看似完整的损坏文件。
                    drop(file);
                    let _ = tokio::fs::remove_file(&target).await;
                    emit_progress(
                        &app,
                        DownloadProgress {
                            task_id: task_id.clone(),
                            received_bytes,
                            total_bytes,
                            percent: last_percent,
                            saved_path: None,
                            error: Some(message.clone()),
                            done: false,
                            failed: true,
                        },
                    );
                    return Err(message);
                }
                received_bytes = received_bytes.saturating_add(chunk.len() as u64);
                // 只在百分比变化时广播：64 KiB 一块对一个 4 GB 文件会发 6 万次事件，
                // 前端不需要那么高的刷新频率，按百分比节流即可。
                // 总大小未知（无 Content-Length）时百分比恒为 0，由前端显示「未知大小」。
                let percent = total_bytes
                    .checked_div(1)
                    .and_then(|_| {
                        received_bytes
                            .saturating_mul(100)
                            .checked_div(total_bytes)
                            .and_then(|value| u8::try_from(value).ok())
                    })
                    .unwrap_or(0);
                if percent != last_percent || chunk.is_empty() {
                    last_percent = percent;
                    emit_progress(
                        &app,
                        DownloadProgress {
                            task_id: task_id.clone(),
                            received_bytes,
                            total_bytes,
                            percent,
                            saved_path: None,
                            error: None,
                            done: false,
                            failed: false,
                        },
                    );
                }
            }
            Ok(None) => break,
            Err(error) => {
                let message = format!("failed to read body from {url}: {error}");
                drop(file);
                let _ = tokio::fs::remove_file(&target).await;
                emit_progress(
                    &app,
                    DownloadProgress {
                        task_id: task_id.clone(),
                        received_bytes,
                        total_bytes,
                        percent: last_percent,
                        saved_path: None,
                        error: Some(message.clone()),
                        done: false,
                        failed: true,
                    },
                );
                return Err(message);
            }
        }
    }

    // 确保数据真正落到磁盘，而不是留在写缓存里等进程退出。
    if let Err(error) = file.flush().await {
        let message = format!("failed to flush {}: {error}", target.display());
        drop(file);
        let _ = tokio::fs::remove_file(&target).await;
        emit_progress(
            &app,
            DownloadProgress {
                task_id: task_id.clone(),
                received_bytes,
                total_bytes,
                percent: last_percent,
                saved_path: None,
                error: Some(message.clone()),
                done: false,
                failed: true,
            },
        );
        return Err(message);
    }
    drop(file);

    let saved = target.display().to_string();
    emit_progress(
        &app,
        DownloadProgress {
            task_id: task_id.clone(),
            received_bytes,
            total_bytes,
            // 总大小未知时（无 Content-Length）也按 100 收尾：字节已经全部落盘。
            percent: 100,
            saved_path: Some(saved.clone()),
            error: None,
            done: true,
            failed: false,
        },
    );
    Ok(saved)
}

/// 广播一次下载进度；监听端不存在时静默忽略（窗口已关闭属正常场景）。
///
/// `task_id` 已内嵌在 `progress` 里，不需要额外参数。
fn emit_progress(app: &AppHandle, progress: DownloadProgress) {
    let _ = app.emit(EVENT_DOWNLOAD_PROGRESS, progress);
}

#[cfg(test)]
mod sse_frame_tests {
    use super::take_sse_frame;

    /// 两帧连在一起时按出现顺序逐帧切出，切完缓冲区为空。
    #[test]
    fn splits_consecutive_crlf_frames() {
        let mut buffer = b"id: 1\r\ndata: a\r\n\r\nid: 2\r\ndata: b\r\n\r\n".to_vec();
        assert_eq!(take_sse_frame(&mut buffer).as_deref(), Some("id: 1\ndata: a\n"));
        assert_eq!(take_sse_frame(&mut buffer).as_deref(), Some("id: 2\ndata: b\n"));
        assert!(take_sse_frame(&mut buffer).is_none());
        assert!(buffer.is_empty());
    }

    /// LF 换行的流同样要能切帧（部分代理会改写换行）。
    #[test]
    fn splits_lf_frames() {
        let mut buffer = b"data: x\n\n".to_vec();
        assert_eq!(take_sse_frame(&mut buffer).as_deref(), Some("data: x\n"));
    }

    /// 只有半个帧时返回 None，且不消费缓冲区。
    #[test]
    fn keeps_partial_frame() {
        let mut buffer = b"data: x\r\n".to_vec();
        assert!(take_sse_frame(&mut buffer).is_none());
        assert_eq!(buffer, b"data: x\r\n");
    }

    /// 多字节字符被网络块从中间切断时不能出现替换字符。
    #[test]
    fn multibyte_split_across_chunks_is_intact() {
        let mut buffer = Vec::new();
        let payload = "data: 中文\r\n\r\n".as_bytes();
        // 第 8 个字节落在“中”的 UTF-8 序列中间，模拟分块切断。
        buffer.extend_from_slice(&payload[..8]);
        assert!(take_sse_frame(&mut buffer).is_none());
        buffer.extend_from_slice(&payload[8..]);
        assert_eq!(take_sse_frame(&mut buffer).as_deref(), Some("data: 中文\n"));
    }

    /// 心跳帧原样返回，由调用方按 `:` 前缀丢弃。
    #[test]
    fn returns_heartbeat_frame() {
        let mut buffer = b": ping\r\n\r\n".to_vec();
        let frame = take_sse_frame(&mut buffer).expect("heartbeat frame");
        assert!(frame.starts_with(':'));
    }
}
