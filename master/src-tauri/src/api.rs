//! 连接配置与连通性探测。
//!
//! v2 起 master 与 core 同进程：会话、终端、文件、屏幕、AI 全部经
//! Tauri command 直调 `Arc<Core>`，本模块不再提供通用 REST 代理。
//! 这里只保留设置页需要的连接配置托管、连通性探测与证书指纹读取，
//! 以及文件传输页仍依赖的二进制下载（下一子项 3d-4 收口）。
use std::error::Error;
use std::path::Path;
use std::sync::RwLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::fs_util::{resolve_download_dir, save_bytes_to_dir};
use crate::tls;

/// HTTP 请求超时，单位毫秒。取 10 秒：足以覆盖同机 REST 查询，
/// 又能在 teamserver 未启动时快速失败，不让界面长时间转圈。
const HTTP_TIMEOUT_MS: u64 = 10_000;

/// 前端事件名：连接配置变化时广播，供状态栏与首页即时刷新。
const EVENT_CONNECTION_CHANGED: &str = "connection-changed";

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

// ── 二进制下载 ────────────────────────────────────────────────────────────────

/// 下载代理：GET 二进制接口，把响应体保存到系统下载目录，返回落盘绝对路径。
///
/// 载荷是可执行文件，按 UTF-8 文本读取会破坏字节；这里直接取 `bytes()` 原样写盘。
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

    // 目录解析与创建统一在 fs_util，与构建脚本导出共用同一套兜底规则。
    let dir = resolve_download_dir(&app)?;
    let target = save_bytes_to_dir(&dir, &filename, &bytes)?;
    Ok(target.display().to_string())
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
