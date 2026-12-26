//! listener 控制与会话命令。
//!
//! 本文件覆盖旧 REST 的 listener 一族命令：列表、详情、创建、增删改、启停、
//! 标记和 TLS 证书热加载。单进程化之后没有 HTTP 路由，命令名与 JSON 参数形状
//! 保持不变，返回体直接是旧 `ListenerSummary` 的序列化结果，前端与 AI 工具
//! 不必为同一份数据记两套字段。
//!
//! 强类型 Service 以 `impl Core` 方法形式提供（`listener_*_typed`），Tauri
//! 命令层直接调用；`*_typed` 小函数服务 `CoreCommand::Listener*` 强类型变体，
//! 二者都只做参数解析与结果序列化，复用同一批强类型方法，业务规则不再有第二份。
//!
//! 命令与后端方法的对应关系（全部集中在 `ListenerManager`）：
//! `list` → `list()`、`show` → `summary()`、`create` → `create()`、
//! `start`/`stop` → `start()`/`stop()`、`update` → `update()`、
//! `delete` → `delete()`、`reload_tls` → `reload_tls_cert()`。

use std::path::Path;

use red_cell_common::ListenerConfig;
use red_cell_common::app_event::AppEvent;
use serde::Serialize;
use serde_json::{Value, json};
use smartlink_core::ai::tools::runtime::{ListenerAction, normalize_listener_name};
use smartlink_core::ai::types::ToolError;
use smartlink_core::now_rfc3339;
use smartlink_edge::listeners::{
    ListenerEventAction, ListenerSummary, listener_event_for_action, listener_removed_event,
};

use super::super::listener_tls::{
    ListenerTlsCertSummary, cleanup_managed_cert_files, ensure_https_listener_cert,
    inspect_listener_tls_cert, read_listener_tls_cert_pem,
};
use super::{Core, LOCAL_ACTOR};

/// `mark` 命令里代表「上线 / 启动」的第一个别名；旧前端两套叫法都在用。
const MARK_START: &str = "start";
/// `mark` 命令里代表「上线 / 启动」的第二个别名。
const MARK_ONLINE: &str = "online";
/// `mark` 命令里代表「下线 / 停止」的第一个别名。
const MARK_STOP: &str = "stop";
/// `mark` 命令里代表「下线 / 停止」的第二个别名。
const MARK_OFFLINE: &str = "offline";

/// listener 后端调用失败的统一错误码，与 `control()` 的口径保持一致。
const LISTENER_ERROR_CODE: &str = "LISTENER_ERROR";
/// JSON 序列化失败的错误码；前端按此码区分「后端失败」和「回包编码失败」。
const SERIALIZE_FAILED_CODE: &str = "SERIALIZE_FAILED";
/// 命令在当前形态下没有后端实现时使用的错误码。
const NOT_SUPPORTED_CODE: &str = "NOT_SUPPORTED";

/// 无正文命令（delete / reload_tls）的确认标记。
///
/// 旧 REST 用 204 表示成功；会话命令必须返回 JSON，这里回显一个显式布尔值，
/// 调用方不必再判断 HTTP 状态码。
const DONE: bool = true;

/// 实时解析出的 TLS 证书元信息（对 `ListenerTlsCertSummary` 的公开只读包装）。
///
/// 原结构体位于 app crate 内部的 `listener_tls` 模块，保持 `pub(crate)`；
/// 强类型 Service 需要把它作为公开方法返回值暴露给 master，因此在这里包一层
/// 并委托 `Serialize`，输出字段形状与原 JSON 完全一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerTlsCertInfo(ListenerTlsCertSummary);

impl Serialize for ListenerTlsCertInfo {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

/// 带实时 TLS 证书摘要的 listener 视图。
#[derive(Debug, Clone, Serialize)]
pub struct ListenerListView {
    /// 基础摘要：name / protocol / state / config。
    #[serde(flatten)]
    pub summary: ListenerSummary,
    /// HTTPS 监听器实时解析出的证书元信息；明文 HTTP 或解析失败时为 `None`（不序列化）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_cert: Option<ListenerTlsCertInfo>,
}

/// 导出 HTTPS 监听器 PEM 证书的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListenerTlsCertExport {
    /// 目标 listener 名称。
    pub name: String,
    /// 建议保存的文件名（`<stem>.crt`）。
    pub filename: String,
    /// PEM 证书正文。
    pub cert_pem: String,
}

/// listener 域强类型服务：`Core` 直接暴露真实 Rust 类型，供 Tauri 命令与
/// `listener.*` 会话命令适配层共同调用，业务规则只保留一份。
impl Core {
    /// 列出全部 listener 摘要，并为 HTTPS 监听器附加实时解析的 `tls_cert` 元信息。
    pub async fn listener_list_typed(&self) -> Result<Vec<ListenerListView>, ToolError> {
        let summaries =
            self.listeners.list().await.map_err(|error| manager_error("列出", None, error))?;
        Ok(summaries.into_iter().map(|summary| self.listener_view(summary)).collect())
    }

    /// 查询单个 listener 摘要，并在 HTTPS 场景附加实时 TLS 证书元信息。
    pub async fn listener_show_typed(&self, raw_name: &str) -> Result<ListenerListView, ToolError> {
        let name = normalize_name(raw_name)?;
        let summary = self
            .listeners
            .summary(name)
            .await
            .map_err(|error| manager_error("查询", Some(name), error))?;
        Ok(self.listener_view(summary))
    }

    /// 创建 listener：自动补齐 HTTPS 持久化自签证书、落库并广播生命周期事件。
    pub async fn listener_create_typed(
        &self,
        mut config: ListenerConfig,
    ) -> Result<ListenerSummary, ToolError> {
        // 旧 REST 在写库前先卡名称：空名会让摘要、删除、启停全部失去锚点。
        if config.name().trim().is_empty() {
            return Err(ToolError::invalid("listener 名称不能为空"));
        }

        ensure_https_listener_cert(Path::new(&self.data_dir), &mut config, false)?;

        // 先取出名字再移动配置，错误消息里仍然能带上具体 listener。
        let name = config.name().to_owned();
        let summary = self
            .listeners
            .create(config)
            .await
            .map_err(|error| manager_error("创建", Some(&name), error))?;
        // 建好即登记生命周期事件，事件流页与会话面板都能立刻看到新监听器。
        broadcast_listener(
            self,
            listener_event_for_action(LOCAL_ACTOR, &summary, ListenerEventAction::Created),
        );
        Ok(summary)
    }

    /// 启动指定 listener，返回操作后的持久化摘要。
    pub async fn listener_start_typed(&self, raw_name: &str) -> Result<ListenerSummary, ToolError> {
        self.listener_set_running_typed(raw_name, ListenerAction::Start).await
    }

    /// 停止指定 listener，返回操作后的持久化摘要。
    pub async fn listener_stop_typed(&self, raw_name: &str) -> Result<ListenerSummary, ToolError> {
        self.listener_set_running_typed(raw_name, ListenerAction::Stop).await
    }

    /// 整体替换 listener 配置，并在配置真的变化时把旧的 payload 构建记录标成过期。
    pub async fn listener_update_typed(
        &self,
        raw_name: &str,
        mut config: ListenerConfig,
    ) -> Result<ListenerSummary, ToolError> {
        let name = normalize_name(raw_name)?;

        // 旧 REST 要求路径上的名字与配置里的名字一致，这里同样拒绝隐式改名。
        if config.name() != name {
            return Err(ToolError::invalid(format!(
                "listener 配置名 `{}` 必须与参数 `name` `{name}` 一致",
                config.name()
            )));
        }

        // 更新语义是整份替换而不是字段合并；缺字段在反序列化阶段就会被拒绝。
        // 先取旧配置做快照：原样重提（或只改空白）不能把可下载的产物误标为过期。
        let old_config = self.listeners.summary(name).await.ok().map(|summary| summary.config);

        // 若为 HTTPS 且新配置清空了证书路径，自动生成持久化自签证书：
        // 旧配置原本有证书（用户主动清空意图重签）或回连主机变化时强制重签覆盖 SAN。
        let force_regenerate = old_config.as_ref().is_some_and(|old| {
            let ListenerConfig::Http(old_http) = old;
            let ListenerConfig::Http(new_http) = &config;
            old_http.cert.is_some() || old_http.hosts != new_http.hosts
        });
        ensure_https_listener_cert(Path::new(&self.data_dir), &mut config, force_regenerate)?;

        let summary = self
            .listeners
            .update(config)
            .await
            .map_err(|error| manager_error("更新", Some(name), error))?;

        if old_config.as_ref() != Some(&summary.config) {
            // 失效失败不阻断更新本身：最多留下一个旧产物，listener 配置已经生效。
            match self
                .db
                .payload_builds()
                .invalidate_done_builds_for_listener(&summary.name, &now_rfc3339())
                .await
            {
                // 没有 done 记录时无事可做，不必打日志刷屏。
                Ok(0) => {}
                Ok(count) => tracing::info!(
                    listener = %summary.name,
                    invalidated = count,
                    "listener 配置变更后已把旧的 payload 构建记录标成过期"
                ),
                Err(error) => tracing::warn!(
                    listener = %summary.name,
                    error = %error,
                    "listener 配置变更后标记旧的 payload 构建记录失败"
                ),
            }
        }

        // 配置已落库；广播放在旧产物失效之后，事件里带的是最终生效的摘要。
        broadcast_listener(
            self,
            listener_event_for_action(LOCAL_ACTOR, &summary, ListenerEventAction::Updated),
        );
        Ok(summary)
    }

    /// 删除 listener（运行中的由 `ListenerManager` 先停止），返回完成标记。
    pub async fn listener_delete_typed(&self, raw_name: &str) -> Result<bool, ToolError> {
        let name = normalize_name(raw_name)?;
        let previous_config = self.listeners.summary(name).await.ok().map(|summary| summary.config);
        // 删除前 manager 会先停掉运行中的监听器；不存在时返回 `ListenerNotFound`。
        self.listeners
            .delete(name)
            .await
            .map_err(|error| manager_error("删除", Some(name), error))?;
        // 仅清理本程序自动生成在 `<data_dir>/certs/` 的自签文件，用户自定义路径不动。
        if let Some(config) = previous_config.as_ref() {
            cleanup_managed_cert_files(Path::new(&self.data_dir), config);
        }
        // 删除成功后再广播，避免「事件已发、删除却失败」的假象。
        broadcast_listener(self, listener_removed_event(LOCAL_ACTOR, name));
        Ok(DONE)
    }

    /// 热加载运行中 HTTPS listener 的证书链与私钥，返回完成标记。
    pub async fn listener_reload_tls_typed(
        &self,
        raw_name: &str,
        cert_pem: &str,
        key_pem: &str,
    ) -> Result<bool, ToolError> {
        let name = normalize_name(raw_name)?;
        // 证书和私钥都按 UTF-8 字节透传，解析、配对和过期校验由传输层完成。
        self.listeners
            .reload_tls_cert(name, cert_pem.as_bytes(), key_pem.as_bytes())
            .await
            .map_err(|error| manager_error("热加载 TLS 证书", Some(name), error))?;
        Ok(DONE)
    }

    /// 导出指定 HTTPS 监听器的 PEM 证书全文与建议文件名。
    pub async fn listener_export_tls_cert_typed(
        &self,
        raw_name: &str,
    ) -> Result<ListenerTlsCertExport, ToolError> {
        let name = normalize_name(raw_name)?;
        let summary = self
            .listeners
            .summary(name)
            .await
            .map_err(|error| manager_error("查询", Some(name), error))?;
        let (cert_pem, filename) = read_listener_tls_cert_pem(&summary.config)?;
        Ok(ListenerTlsCertExport { name: summary.name, filename, cert_pem })
    }

    /// 启停共用实现：补齐 HTTPS 证书、调用 manager、广播事件并返回摘要。
    async fn listener_set_running_typed(
        &self,
        raw_name: &str,
        action: ListenerAction,
    ) -> Result<ListenerSummary, ToolError> {
        // 与 `param_name` 共用同一归一化口径，命令通道与工具通道不会出现分歧。
        let name = normalize_name(raw_name)?;

        // 启动 HTTPS 监听器前兜底补齐持久化自签证书（兼容历史缺证书配置）。
        if matches!(action, ListenerAction::Start)
            && let Ok(existing) = self.listeners.summary(name).await
        {
            let mut config = existing.config;
            if ensure_https_listener_cert(Path::new(&self.data_dir), &mut config, false)? {
                let _ = self.listeners.update(config).await;
            }
        }

        let result = match action {
            // 启动会绑定端口并派生 accept 循环，失败原因以 ListenerManagerError 原样透出。
            ListenerAction::Start => self.listeners.start(name).await,
            // 停止只关监听套接字，已建立的回连会话保持不动。
            ListenerAction::Stop => self.listeners.stop(name).await,
        };

        let summary = result.map_err(|error| {
            ToolError::api(
                LISTENER_ERROR_CODE,
                format!("{} listener `{name}` 失败：{error}", action.as_str()),
            )
        })?;

        // 启停成功才广播：失败由命令错误返回给调用方，不伪装成状态变更。
        // 启动与停止在线上格式里都是 ListenerMark，靠 mark 文本区分。
        let event_action = match action {
            ListenerAction::Start => ListenerEventAction::Started,
            ListenerAction::Stop => ListenerEventAction::Stopped,
        };
        broadcast_listener(self, listener_event_for_action(LOCAL_ACTOR, &summary, event_action));
        Ok(summary)
    }

    /// 给摘要附加实时解析的 TLS 证书元信息；明文 HTTP 或解析失败时保持 `None`。
    fn listener_view(&self, summary: ListenerSummary) -> ListenerListView {
        let tls_cert = inspect_listener_tls_cert(Path::new(&self.data_dir), &summary.config)
            .map(ListenerTlsCertInfo);
        ListenerListView { summary, tls_cert }
    }
}

/// `listener.*` 会话命令的统一分发入口；命令名不匹配时返回 `None`。
///
/// 强类型 `CoreCommand` 已直连各 `*_typed` 入口，这里保留为旧 JSON 参数
/// 形状的兼容层。`Some(Err(..))` 表示命令命中但执行失败（参数错误也算失败）。
#[allow(dead_code)]
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    // 单一出口：命中任何分支都返回 `Some`，未命中的命令落到最后的 `_` 分支。
    let out = match command {
        // 列出全部已持久化的 listener，返回裸数组，对齐旧 `GET /listeners`。
        "listener.list" => list_json(core).await,
        // 单个 listener 详情，对齐旧 `GET /listeners/{name}`。
        "listener.show" => show_json(core, params).await,
        // 新建 listener，参数就是完整的 `ListenerConfig`。
        "listener.create" => create_json(core, params).await,
        // 启停复用 `control()`，保证命令通道与 `ListenerControl` 行为完全一致。
        "listener.start" => start_stop(core, params, ListenerAction::Start).await,
        "listener.stop" => start_stop(core, params, ListenerAction::Stop).await,
        // 整体替换配置，对齐旧 `PUT /listeners/{name}`。
        "listener.update" => update_json(core, params).await,
        // 删除，对齐旧 `DELETE /listeners/{name}`（旧版返回 204 无正文）。
        "listener.delete" => delete_json(core, params).await,
        // mark 是 start / stop 的别名层，旧前端用 online / offline 的叫法。
        "listener.mark" => mark(core, params).await,
        // 访问控制已在 v2 删除（没有 operator / RBAC），保留命令名只为给出明确错误。
        "listener.access" | "listener.set_access" => removed_access(command, params),
        // TLS 证书热加载，对齐旧 `POST /listeners/{name}/tls-cert`。
        "listener.reload_tls" => reload_tls_json(core, params).await,
        // 导出 HTTPS 监听器的 PEM 证书内容，供前端一键保存或分发固定证书。
        "listener.export_tls_cert" => export_tls_cert_json(core, params).await,
        // 不认识的命令交回上层，继续匹配其它业务模块。
        _ => return None,
    };
    Some(out)
}

/// 读取必填字符串参数；缺失或类型不符时直接报参数错误。
fn param_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    // 只接受 JSON 字符串；数字、布尔值和 null 都按缺参处理，不做隐式转换。
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 归一化 listener 名称：去掉首尾空白，空串直接报参数错误。
///
/// `param_name` 与强类型 Service 共用这一口径：前者来自 JSON 的 `name` 字段，
/// 后者来自 Tauri 命令或 `CoreCommand::ListenerControl` 的参数，所有入口都必须
/// 拒绝空名，否则仓储层会出现无法定位的 listener 记录。
fn normalize_name(raw: &str) -> Result<&str, ToolError> {
    normalize_listener_name(raw)
}

/// 读取必填的 `name` 参数，并做 trim 与空串校验。
///
/// 旧 REST 的 `{name}` 是路径段，不可能为空；会话命令走 JSON，调用方可能传
/// 空串或纯空格，这里统一在入口拦掉，避免把空名传进仓储层再报难懂的错误。
fn param_name(params: &Value) -> Result<&str, ToolError> {
    normalize_name(param_str(params, "name")?)
}

/// 把后端结构序列化成 JSON。
///
/// `what` 只用于错误消息，让「列表失败」和「摘要失败」在日志里能区分开。
fn serialize<S: serde::Serialize>(value: &S, what: &str) -> Result<Value, ToolError> {
    // 走 `to_value` 与旧 REST 的 serde 输出一致，字段名和可选字段的取舍由类型自身决定。
    serde_json::to_value(value).map_err(|error| {
        ToolError::api(SERIALIZE_FAILED_CODE, format!("序列化 {what} 失败：{error}"))
    })
}

/// 包装 `ListenerManagerError`：统一错误码，消息带上动作和 listener 名。
///
/// 列表这类没有单个对象的调用传 `None`，消息里就不出现反引号包裹的名字。
fn manager_error(action: &str, name: Option<&str>, error: impl std::fmt::Display) -> ToolError {
    // 错误码固定在 `LISTENER_ERROR`，与 `control()` 和旧 REST 的 4xx/5xx 映射口径一致。
    let detail = match name {
        Some(name) => format!("{action} listener `{name}` 失败：{error}"),
        None => format!("{action} listener 失败：{error}"),
    };
    ToolError::api(LISTENER_ERROR_CODE, detail)
}

/// 把配置 JSON 反序列化成完整的 `ListenerConfig`。
///
/// 反序列化失败按参数错误返回，避免把 serde 的内部细节当成后端故障。
fn parse_config(value: Value) -> Result<ListenerConfig, ToolError> {
    serde_json::from_value(value)
        .map_err(|error| ToolError::invalid(format!("listener 配置非法：{error}")))
}

/// 从会话参数里还原完整的 `ListenerConfig`。
///
/// 会话层把 listener 名放在顶层 `name`，而配置自己的 `name` 在 `config.name`
/// 里；反序列化前摘掉顶层这个键，只留下相邻标签所需的 `protocol` 与 `config`，
/// 避免额外字段干扰解析。
fn config_from_params(params: &Value) -> Result<ListenerConfig, ToolError> {
    let mut value = params.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("name");
    }
    // 顶层 `name` 只用于定位路径；`ListenerConfig` 的字段名在 `config.name` 里。
    parse_config(value)
}

/// 列出全部 listener；返回裸数组，与旧 `GET /listeners` 的 `Vec<ListenerSummary>` 同形，
/// 并为 HTTPS 监听器附加解析后的 `tls_cert` 证书详情。
async fn list_json(core: &Core) -> Result<Value, ToolError> {
    let views = core.listener_list_typed().await?;
    let mut out = Vec::with_capacity(views.len());
    for view in &views {
        out.push(serialize(view, "listener 摘要")?);
    }
    Ok(Value::Array(out))
}

/// 强类型入口：列出全部 listener。
pub(super) async fn list_typed(core: &Core) -> Result<Value, ToolError> {
    list_json(core).await
}

/// 强类型入口：查询单个 listener 摘要。
pub(super) async fn show_typed(core: &Core, raw_name: &str) -> Result<Value, ToolError> {
    let name = normalize_name(raw_name)?;
    let view = core.listener_show_typed(name).await?;
    serialize(&view, "listener 摘要")
}

/// 查询单个 listener 摘要；名字不存在时由仓储层给出 `ListenerNotFound`。
async fn show_json(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let name = param_name(params)?;
    show_typed(core, name).await
}

/// 导出指定 HTTPS 监听器的 PEM 证书全文与建议文件名。
async fn export_tls_cert_json(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let name = param_name(params)?;
    let exported = core.listener_export_tls_cert_typed(name).await?;
    serialize(&exported, "listener TLS 证书导出结果")
}

/// 把 listener 生命周期事件广播到进程内总线，供事件流页等订阅者实时展示。
///
/// 广播是旁路观察：没有订阅者（窗口未打开）或订阅落后都不影响命令本身，
/// 已经生效的 listener 变更不能被 UI 状态拖累。返回的接收者数量只用于
/// 调试日志诊断，调用点不依赖它。
fn broadcast_listener(core: &Core, event: AppEvent) {
    let receivers = core.bus.broadcast(event);
    tracing::debug!(receivers, "listener 生命周期事件已广播");
}

/// 创建 listener：参数即完整 `ListenerConfig`，成功后返回新摘要。
///
/// 若为 HTTPS 且未指定自定义证书路径，自动在 `<data_dir>/certs/` 生成并落盘
/// 持久化自签证书（ECDSA P-256），保证重启指纹稳定且 Specter / Phantom 构建
/// 时能自动内嵌固定证书。
async fn create_json(core: &Core, params: &Value) -> Result<Value, ToolError> {
    // 协议标签由 `ListenerConfig` 的 serde 属性决定，这里不做二次解释。
    let config = parse_config(params.clone())?;
    create_typed(core, config).await
}

/// 强类型入口：创建 listener，返回新摘要。
pub(super) async fn create_typed(core: &Core, config: ListenerConfig) -> Result<Value, ToolError> {
    let summary = core.listener_create_typed(config).await?;
    serialize(&summary, "listener 摘要")
}

/// `listener.start` / `listener.stop` 的共用实现。
///
/// 返回体与 `control()` 完全一致，前端可直接拿返回值刷新对应行。
async fn start_stop(
    core: &Core,
    params: &Value,
    action: ListenerAction,
) -> Result<Value, ToolError> {
    let name = param_name(params)?;
    // 启停逻辑只保留在 `control()` 一处，避免两条入口将来改出差异。
    control(core, name, action).await
}

/// 强类型入口：整体替换 listener 配置。
pub(super) async fn update_typed(
    core: &Core,
    raw_name: &str,
    config: ListenerConfig,
) -> Result<Value, ToolError> {
    let name = normalize_name(raw_name)?;
    let summary = core.listener_update_typed(name, config).await?;
    serialize(&summary, "listener 摘要")
}

/// 整体替换 listener 配置，并在配置真的变化时把旧的 payload 构建记录标成过期。
async fn update_json(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let name = param_name(params)?;
    let config = config_from_params(params)?;
    update_typed(core, name, config).await
}

/// 强类型入口：删除 listener。
pub(super) async fn delete_typed(core: &Core, raw_name: &str) -> Result<Value, ToolError> {
    let name = normalize_name(raw_name)?;
    let deleted = core.listener_delete_typed(name).await?;
    // 旧 REST 返回 204 无正文；这里回显被删对象，便于前端直接更新本地列表。
    Ok(json!({ "name": name, "deleted": deleted }))
}

/// 删除 listener；运行中的会先被停止（由 `ListenerManager` 内部处理）。
async fn delete_json(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let name = param_name(params)?;
    delete_typed(core, name).await
}

/// 强类型入口：按已解析动作启停 listener。
pub(super) async fn mark_typed(
    core: &Core,
    raw_name: &str,
    action: ListenerAction,
) -> Result<Value, ToolError> {
    let name = normalize_name(raw_name)?;
    control(core, name, action).await
}

/// `listener.mark` 的别名层：`start|online` 走启动，`stop|offline` 走停止。
async fn mark(core: &Core, params: &Value) -> Result<Value, ToolError> {
    // 先取名字再解析 mark：两个必填参数都缺时先报 `name`，与旧会话层一致。
    let name = param_name(params)?;
    mark_typed(core, name, parse_mark(param_str(params, "mark")?)?).await
}

/// 把 `mark` 的四个别名解析成启停动作。
///
/// 旧 REST 的 mark 匹配不区分大小写，`online` / `offline` 是旧前端对
/// `start` / `stop` 的叫法；两条路径最终都落到同一个 `control()`。
fn parse_mark(raw: &str) -> Result<ListenerAction, ToolError> {
    let mark = raw.trim();
    if mark.eq_ignore_ascii_case(MARK_START) || mark.eq_ignore_ascii_case(MARK_ONLINE) {
        Ok(ListenerAction::Start)
    } else if mark.eq_ignore_ascii_case(MARK_STOP) || mark.eq_ignore_ascii_case(MARK_OFFLINE) {
        Ok(ListenerAction::Stop)
    } else {
        Err(ToolError::invalid(format!("不支持的 mark `{mark}`；只能是 start/online/stop/offline")))
    }
}

/// `listener.access` / `listener.set_access` 在 v2 没有后端实现。
///
/// v1 的 `ts_listener_allowed_operators` 表已由 `drop_operator_tables` 迁移删除，
/// 单机单用户形态也没有 operator / RBAC 概念；这两个命令名只是留在 AI 白名单里
/// （`core/src/ai/tools/api.rs`）。这里明确回 NOT_SUPPORTED，避免模型误以为成功。
fn removed_access(command: &str, params: &Value) -> Result<Value, ToolError> {
    // 旧会话层先校验路径参数 `name` 再发 REST；这里保持同样的失败顺序，
    // 缺名时返回参数错误，而不是把问题掩盖成「功能已废除」。
    let name = param_name(params)?;
    Err(ToolError::api(
        NOT_SUPPORTED_CODE,
        format!(
            "{command} 在 v2 已废除（listener `{name}`）：单机单用户没有 operator / RBAC，listener 不区分访问者"
        ),
    ))
}

/// 强类型入口：热加载运行中 HTTPS listener 的证书。
pub(super) async fn reload_tls_typed(
    core: &Core,
    raw_name: &str,
    cert_pem: &str,
    key_pem: &str,
) -> Result<Value, ToolError> {
    let name = normalize_name(raw_name)?;
    let reloaded = core.listener_reload_tls_typed(name, cert_pem, key_pem).await?;
    Ok(json!({ "name": name, "reloaded": reloaded }))
}

/// 热加载运行中 HTTPS listener 的证书；旧 REST 走 `POST /listeners/{name}/tls-cert`。
///
/// `ListenerManager` 要求证书链与私钥同时给出，这里把两个 PEM 原样传下去，
/// 校验（解析、配对、过期检查）都在传输层完成。
async fn reload_tls_json(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let name = param_name(params)?;
    let cert_pem = param_str(params, "cert_pem")?;
    let key_pem = param_str(params, "key_pem")?;
    reload_tls_typed(core, name, cert_pem, key_pem).await
}

/// 启动或停止指定 listener，返回操作后的持久化摘要。
///
/// 返回体直接序列化 `ListenerSummary`（name / protocol / state / config），
/// 与 `listener.list` 的元素同形，前端和 AI 都不必记两套字段。
pub(super) async fn control(
    core: &Core,
    name: &str,
    action: ListenerAction,
) -> Result<Value, ToolError> {
    let summary = match action {
        ListenerAction::Start => core.listener_start_typed(name).await?,
        ListenerAction::Stop => core.listener_stop_typed(name).await?,
    };
    serde_json::to_value(&summary).map_err(|error| {
        ToolError::api(SERIALIZE_FAILED_CODE, format!("序列化 listener 摘要失败：{error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::ListenerProtocol;

    /// 序列化失败的测试替身：`Serialize` 一被调用就返回错误。
    ///
    /// 用自定义类型而不是 NaN 之类的边界值，是为了让「回包编码失败」这条
    /// 分支的触发条件显式可读，不依赖 serde_json 对特殊浮点的处理细节。
    struct BrokenValue;

    impl serde::Serialize for BrokenValue {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(<S::Error as serde::ser::Error>::custom("故意失败"))
        }
    }

    /// 最小合法 listener 参数；测试里按需替换字段。
    fn http_config_params() -> Value {
        json!({
            "name": "alpha",
            "protocol": "http",
            "config": {
                "name": "alpha",
                "hosts": ["10.0.0.5"],
                "host_bind": "0.0.0.0",
                "host_rotation": "random",
                "port_bind": 8080,
                "port_conn": 443,
                "secure": false,
            },
        })
    }

    /// 必填字符串参数只接受 JSON 字符串；缺键与类型不符都报 INVALID_ARGS 并点名键。
    #[test]
    fn param_str_accepts_only_strings() {
        let params = json!({ "name": " alpha ", "port": 8080, "empty": null });
        assert_eq!(param_str(&params, "name").unwrap(), " alpha ");
        for key in ["port", "empty", "missing"] {
            let error = param_str(&params, key).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
            assert!(error.message.contains(key), "{error:?}");
        }
    }

    /// `param_name` 走共享归一化：去首尾空白、拒空串、缺键按参数错误。
    #[test]
    fn param_name_trims_and_rejects_blank_names() {
        assert_eq!(param_name(&json!({ "name": "  alpha  " })).unwrap(), "alpha");

        for raw in ["", "   ", "\t\n"] {
            let error = param_name(&json!({ "name": raw })).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
            assert_eq!(error.message, "listener 名称不能为空");
        }

        let error = param_name(&json!({})).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("`name`"), "{error:?}");
    }

    /// `control()` 与 `param_name` 共用同一个归一化函数，口径不会漂移。
    #[test]
    fn normalize_name_is_shared_by_control_and_param_name() {
        assert_eq!(normalize_name("  alpha  ").unwrap(), "alpha");
        let error = normalize_name(" \t ").unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "listener 名称不能为空");
    }

    /// mark 的四个别名都要被识别，匹配不区分大小写且容忍首尾空白。
    #[test]
    fn parse_mark_maps_all_aliases() {
        for raw in ["start", "START", " Online ", "online"] {
            assert_eq!(parse_mark(raw).unwrap(), ListenerAction::Start, "{raw:?}");
        }
        for raw in ["stop", "STOP", " offline ", "Offline"] {
            assert_eq!(parse_mark(raw).unwrap(), ListenerAction::Stop, "{raw:?}");
        }
    }

    /// 未知 mark 报 INVALID_ARGS；消息回显 trim 后的原值并列出四个合法值。
    #[test]
    fn parse_mark_rejects_unknown_values() {
        for raw in ["pause", "  pause  ", ""] {
            let error = parse_mark(raw).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
            assert!(error.message.contains("不支持的 mark"), "{error:?}");
            assert!(error.message.contains("start/online/stop/offline"), "{error:?}");
        }

        // 空白先被裁掉再回显，避免消息里出现一长串空格造成误读。
        let error = parse_mark("  pause  ").unwrap_err();
        assert!(error.message.contains("`pause`"), "{error:?}");
    }

    /// 后端错误包装统一用 LISTENER_ERROR；有名字时消息里带反引号包裹的名字。
    #[test]
    fn manager_error_includes_action_and_optional_name() {
        let named = manager_error("启动", Some("alpha"), "端口被占用");
        assert_eq!(named.code, LISTENER_ERROR_CODE);
        assert_eq!(named.message, "启动 listener `alpha` 失败：端口被占用");

        let unnamed = manager_error("列出", None, "数据库不可用");
        assert_eq!(unnamed.code, LISTENER_ERROR_CODE);
        assert_eq!(unnamed.message, "列出 listener 失败：数据库不可用");
    }

    /// 配置还原只认 `protocol` + `config`：顶层 `name` 会被摘掉，不参与反序列化。
    #[test]
    fn config_from_params_drops_toplevel_name() {
        let config = config_from_params(&http_config_params()).unwrap();
        assert_eq!(config.name(), "alpha");
        assert_eq!(config.protocol(), ListenerProtocol::Http);
    }

    /// 未知协议与缺必填字段都归为参数错误，消息统一带 `listener 配置非法` 前缀。
    #[test]
    fn config_from_params_rejects_invalid_configs() {
        let unknown_protocol = json!({ "protocol": "tcp", "config": { "name": "alpha" } });
        let missing_field = json!({
            "protocol": "http",
            "config": {
                "name": "alpha",
                "host_rotation": "random",
                "port_bind": 8080,
            },
        });

        for params in [unknown_protocol, missing_field] {
            let error = config_from_params(&params).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
            assert!(error.message.starts_with("listener 配置非法："), "{error:?}");
        }
    }

    /// 列表 / 详情视图序列化后与裸 `ListenerSummary` 同形，`tls_cert` 为 `None` 时不出现。
    #[test]
    fn listener_view_flattens_summary_and_omits_empty_tls_cert() {
        use smartlink_core::database::{ListenerStatus, PersistedListenerState};

        let summary = ListenerSummary {
            name: "alpha".to_owned(),
            protocol: ListenerProtocol::Http,
            state: PersistedListenerState { status: ListenerStatus::Stopped, last_error: None },
            config: config_from_params(&http_config_params()).unwrap(),
        };
        let view = ListenerListView { summary: summary.clone(), tls_cert: None };

        assert_eq!(serialize(&view, "测试值").unwrap(), serialize(&summary, "测试值").unwrap());
    }

    /// 已废除的访问控制命令先校验名字，再回 NOT_SUPPORTED 并说明原因。
    #[test]
    fn removed_access_validates_name_then_reports_not_supported() {
        let error = removed_access("listener.access", &json!({ "name": "  alpha  " })).unwrap_err();
        assert_eq!(error.code, NOT_SUPPORTED_CODE);
        assert!(error.message.contains("listener.access"), "{error:?}");
        assert!(error.message.contains("listener `alpha`"), "{error:?}");
        assert!(error.message.contains("RBAC"), "{error:?}");

        let missing = removed_access("listener.set_access", &json!({})).unwrap_err();
        assert_eq!(missing.code, "INVALID_ARGS");
        assert!(missing.message.contains("`name`"), "{missing:?}");
    }

    /// 正常值序列化成对应 JSON；编码失败统一回 SERIALIZE_FAILED 并点名对象。
    #[test]
    fn serialize_reports_failures_with_context() {
        assert_eq!(serialize(&"ok", "测试值").unwrap(), json!("ok"));

        let error = serialize(&BrokenValue, "测试值").unwrap_err();
        assert_eq!(error.code, SERIALIZE_FAILED_CODE);
        assert!(error.message.contains("序列化 测试值 失败"), "{error:?}");
    }

    /// 常量取值与 mark 别名表保持一一对应，改名时测试会先报警。
    #[test]
    fn constants_match_documented_values() {
        assert_eq!(MARK_START, "start");
        assert_eq!(MARK_ONLINE, "online");
        assert_eq!(MARK_STOP, "stop");
        assert_eq!(MARK_OFFLINE, "offline");
        assert_eq!(LISTENER_ERROR_CODE, "LISTENER_ERROR");
        assert_eq!(SERIALIZE_FAILED_CODE, "SERIALIZE_FAILED");
        assert_eq!(NOT_SUPPORTED_CODE, "NOT_SUPPORTED");
    }
}
