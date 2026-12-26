//! 载荷构建与产物管理命令。
//!
//! 覆盖旧 REST 的 payload 端点：构建、列表、导入、下载、删除、能力查询、
//! Phantom 构建脚本与构建任务状态。构建任务走后台 tokio 落库，工具链缺失时写进记录，绝不 panic。
//! 产物落盘、库内只留路径与 SHA-256：SQLite 文件只随记录条数增长，不随产物大小增长。

use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use red_cell_common::app_event::{AppEvent, EventMeta, EventPayload};
use red_cell_common::operator::BuildPayloadMessageInfo;
use serde::Serialize;
use serde_json::{Map, Value, json};
use smartlink_core::PayloadBuilderService;
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::{
    ArtifactStore, Database, PayloadBuildRecord, PayloadBuildRepository,
};
use smartlink_core::events::EventBus;
use smartlink_core::payload_builder::PayloadBuildError;
use smartlink_core::payload_builder::phantom_build_supported_on_current_host;
use smartlink_core::payload_builder::rust_agent::{
    build_script_filename, render_phantom_build_script, rust_agent_build_env,
};
use smartlink_core::payload_ecdh::ecdh_pub_key_for_archon_build;
use smartlink_core::{next_task_id, now_rfc3339};
use smartlink_edge::listeners::{ListenerManagerError, ListenerSummary};
use tracing::{info, warn};

use super::super::listener_tls::ensure_https_listener_cert;
use super::Core;

/// 未指定 agent 时的默认构建目标（主推 Specter，不再默认 Demon）。
const DEFAULT_AGENT_TYPE: &str = "specter";
/// ELF 文件头魔数、e_machine 偏移与 x86-64 取值（Phantom 只支持 64 位）。
const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELF_E_MACHINE_OFFSET: usize = 18;
const ELF_HEADER_MIN_LEN: usize = ELF_E_MACHINE_OFFSET + 2;
const ELF_MACHINE_X86_64: u16 = 0x3E;
/// 导入载荷的固定格式、架构、agent 名与默认文件名，保证列表/下载口径一致。
const PHANTOM_IMPORT_FORMAT: &str = "elf";
const PHANTOM_IMPORT_ARCH: &str = "x64";
const PHANTOM_IMPORT_AGENT: &str = "Phantom";
const PHANTOM_IMPORT_DEFAULT_NAME: &str = "phantom.x64.elf";
/// Phantom 构建脚本的环境变量前缀。
const PHANTOM_BUILD_ENV_PREFIX: &str = "PHANTOM";
/// 文件名长度上限与白名单字符；刻意不含引号、反斜杠、分号和控制字符。
const MAX_FILENAME_LEN: usize = 128;
const SAFE_FILENAME_CHARS: &[char] = &[
    '.', '_', '-', ' ', '(', ')', '[', ']', ',', '=', '&', '\'', '+', '#', '%', '~', '!', '$', '@',
    '^',
];
/// `done` 状态载荷在磁盘上保留的最大份数；更早的构建产物连文件带记录一起删掉。
///
/// 20 份足够覆盖「最近构建的几个版本 + 回滚一两次」，再往前翻旧产物没有实际意义。
const PAYLOAD_ARTIFACT_KEEP: i64 = 20;
/// `done` 状态载荷在磁盘上占用的总字节上限（按 profile 计）；超过后从最旧的删起。
///
/// 份数上限只能约束「留几次构建」，约束不了体积：一个 Specter 产物就有 20 MB 上下，
/// 20 份能到 400 MB。字节上限是给这种大产物兜底的第二道闸。
const PAYLOAD_ARTIFACT_MAX_BYTES: i64 = 256 * 1024 * 1024;

/// 已构建载荷的摘要视图；字段与旧 REST 的 `PayloadSummary` 同形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadSummary {
    /// 构建记录 ID。
    pub id: String,
    /// 产物文件名。
    pub name: String,
    /// 目标架构（x64 / x86）。
    pub arch: String,
    /// 输出格式。
    pub format: String,
    /// 内嵌的回连 listener 名。
    pub listener: String,
    /// 构建时间（UTC RFC 3339）。
    pub built_at: String,
    /// 产物字节数；历史记录可能为空。
    pub size_bytes: Option<u64>,
}

/// 提交构建任务的受理回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadBuildAccepted {
    /// 后台构建任务 ID，用于轮询 `payload.job`。
    pub job_id: String,
}

/// 构建任务状态视图；字段与旧 REST 任务响应一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadJobStatus {
    /// 构建任务 ID。
    pub job_id: String,
    /// 任务状态：pending / running / done / error。
    pub status: String,
    /// 请求构建的 agent 类型。
    pub agent_type: String,
    /// 构建成功后的载荷 ID；非 done 状态为 null。
    pub payload_id: Option<String>,
    /// 产物字节数；构建成功才有值。
    pub size_bytes: Option<u64>,
    /// 失败原因；成功时为 null。
    pub error: Option<String>,
    /// Archon DLL 的随机导出名；其他类型不返回该字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_name: Option<String>,
}

/// 当前主机的构建能力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadCapabilities {
    /// Phantom 是否能在当前主机构建。
    pub phantom_buildable: bool,
    /// 宿主操作系统标识。
    pub platform: String,
}

/// 导入外部 Phantom ELF 的回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadImportSummary {
    /// 新载荷记录 ID。
    pub payload_id: String,
    /// 落库后的产物名。
    pub name: String,
    /// 产物字节数。
    pub size_bytes: u64,
}

/// 产物下载的 base64 信封，字段与旧会话协议一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadDownloadEnvelope {
    /// 固定为 `base64`。
    pub encoding: &'static str,
    /// 产物正文的 base64 编码。
    pub data: String,
}

/// 删除载荷记录的确认回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PayloadDeleted {
    /// 固定为 true；旧 REST 用 204 表达成功。
    pub deleted: bool,
}

/// Phantom 构建脚本导出结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadBuildScript {
    /// 构建脚本正文。
    pub script: String,
    /// 建议保存的文件名。
    pub filename: String,
}

/// 清空载荷构建缓存的回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PayloadCacheFlush {
    /// 删除的缓存文件条数。
    pub flushed: u64,
}

/// 读取必填字符串参数；缺失时给出统一的参数错误。
fn param_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 读取可选字符串参数；缺省或非字符串时返回 `None`。
fn param_opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// i64 转 u64；越界饱和，不 panic。
fn to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}
/// usize 转 u64；仅 128 位平台可能越界。
fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}
/// u64 转 i64；越界饱和，保证 SQLite 绑定始终合法。
fn i64_from_u64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// 查询 listener；不存在与其他失败分开报码，三个命令共用。
///
/// 若命中 HTTPS 监听器但尚未持久化证书，这里顺手补签落盘并回写配置，
/// 确保 Specter / Phantom 构建产物一定能读到 `PINNED_CERT_PEM`。
async fn listener_summary(
    core: &Core,
    listener: &str,
    code: &str,
) -> Result<ListenerSummary, ToolError> {
    let summary = match core.listeners.summary(listener).await {
        Ok(summary) => summary,
        Err(ListenerManagerError::ListenerNotFound { .. }) => {
            return Err(ToolError::not_found(format!("listener '{listener}' not found")));
        }
        Err(error) => {
            return Err(ToolError::api(
                code,
                format!("failed to look up listener '{listener}': {error}"),
            ));
        }
    };

    let mut config = summary.config.clone();
    if ensure_https_listener_cert(Path::new(&core.data_dir), &mut config, false)? {
        return core.listeners.update(config).await.map_err(|error| {
            ToolError::api(
                code,
                format!("failed to persist auto-generated TLS cert for '{listener}': {error}"),
            )
        });
    }

    Ok(summary)
}

/// CLI 短格式名映射到 Havoc 构建器长名。
///
/// 五种档位：`exe` / `dll` 是常规 PE；`bin` 是带 PE 加载头的 shellcode；
/// `staged` 是先落地再拉取后续 shellcode 的 stager 可执行文件；
/// `raw` 是裸 shellcode（x64 才有 DllLdr 前置块）。长名写错会被 core 拒绝。
fn cli_format_to_havoc(format: &str) -> Result<&'static str, String> {
    match format {
        "exe" => Ok("Windows Exe"),
        "dll" => Ok("Windows Dll"),
        "bin" => Ok("Windows Shellcode"),
        // 兼容完整写法，UI 只发短名，命令行/脚本可直接用完整写法
        "staged" | "staged-shellcode" => Ok("Windows Shellcode Staged"),
        // 裸 shellcode 没有自带入口，需外部加载器注入
        "raw" | "raw-shellcode" => Ok("Windows Raw Shellcode"),
        other => {
            Err(format!("unsupported format '{other}': expected exe, dll, bin, staged, or raw"))
        }
    }
}

/// agent 名归一化为 PascalCase（大小写不敏感；仅支持 Specter / Phantom / Archon）。
fn normalize_agent_type(agent: &str) -> Result<&'static str, String> {
    match agent.to_ascii_lowercase().as_str() {
        "archon" => Ok("Archon"),
        "phantom" => Ok("Phantom"),
        "specter" => Ok("Specter"),
        other => {
            Err(format!("unsupported agent type '{other}': expected specter, phantom, or archon"))
        }
    }
}

/// 清洗文件名；只保留白名单字符，清洗后可能为空（由调用方校验前缀）。
fn sanitize_filename(raw: &str) -> String {
    let mut out: String =
        raw.trim()
            .chars()
            .take(MAX_FILENAME_LEN)
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || SAFE_FILENAME_CHARS.contains(&ch) {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
    // 纯点文件名（"." / ".."）在文件系统里有特殊含义，直接丢弃主体。
    if !out.is_empty() && out.chars().all(|ch| ch == '.') {
        out.clear();
    }
    out
}

/// 命令分发入口；命令名不匹配时返回 `None`，交由上层继续匹配。
///
/// 强类型 `CoreCommand` 已直连各 `*_typed` 入口，这里保留为旧 JSON 参数
/// 形状的兼容层（测试仍直接调用）。
#[allow(dead_code)]
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "payload.build" => build(core, params).await,
        "payload.list" => list(core).await,
        "payload.import" => import(core, params).await,
        "payload.download" => download(core, params).await,
        "payload.delete" => delete(core, params).await,
        "payload.capabilities" => to_json_value(&core.payload_capabilities()),
        "payload.build_script" => build_script(core, params).await,
        "payload.job" => job(core, params).await,
        // 工具白名单里同时存在点号与连字符两种写法，历史调用方各用一半，
        // 这里一并认下，避免同一个动作出现两条失败路径。
        "payload_cache.flush" | "payload-cache.flush" => flush_cache(core).await,
        _ => return None,
    };
    Some(out)
}

/// 把强类型结果序列化成工具协议要求的 JSON；失败只可能来自结构实现错误。
fn to_json_value<T: Serialize>(value: &T) -> Result<Value, ToolError> {
    serde_json::to_value(value)
        .map_err(|error| ToolError::api("SERIALIZE_ERROR", format!("序列化结果失败：{error}")))
}

/// 当前主机能力：Phantom 是否可构建 + 平台标识。
fn capabilities() -> PayloadCapabilities {
    PayloadCapabilities {
        phantom_buildable: phantom_build_supported_on_current_host(),
        platform: std::env::consts::OS.to_owned(),
    }
}

/// 列出构建完成的载荷，参数解析后调用强类型服务。
async fn list(core: &Core) -> Result<Value, ToolError> {
    let items = core.payload_list().await?;
    to_json_value(&items)
}

/// 强类型入口：列出构建完成的载荷摘要。
pub(super) async fn list_typed(core: &Core) -> Result<Value, ToolError> {
    list(core).await
}

/// 强类型入口：查询当前主机的构建能力。
pub(super) fn capabilities_typed(core: &Core) -> Result<Value, ToolError> {
    to_json_value(&core.payload_capabilities())
}

/// 强类型入口：提交载荷构建任务。
pub(super) async fn build_typed(
    core: &Core,
    listener: &str,
    arch: &str,
    format: &str,
    agent: Option<&str>,
    sleep: Option<u64>,
) -> Result<Value, ToolError> {
    let accepted = core.payload_build(listener, arch, format, agent, sleep).await?;
    to_json_value(&accepted)
}

/// 提交构建任务：解析参数后调用强类型服务。
async fn build(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let listener = param_str(params, "listener")?;
    let arch = param_str(params, "arch")?;
    let format = param_str(params, "format")?;
    let agent = param_opt_str(params, "agent");
    let sleep = params.get("sleep").and_then(Value::as_u64);
    build_typed(core, listener, arch, format, agent, sleep).await
}

/// 载荷构建事件发送方标签，供事件流与前端识别。
const PAYLOAD_EVENT_USER: &str = "payload";

/// 向进程内事件总线广播载荷状态变更（旧信封 EventCode::Gate），供前端即时刷新构建状态与列表。
fn emit_payload_event(bus: &EventBus, status: &str, job_id: &str) {
    let event = AppEvent::BuildPayloadMessage(EventPayload::new(
        EventMeta::new(PAYLOAD_EVENT_USER, now_rfc3339()),
        BuildPayloadMessageInfo { message_type: status.to_owned(), message: job_id.to_owned() },
    ));
    bus.broadcast(event);
}

/// 后台执行编译并落库；所有失败只写 error 字段，绝不 panic。
async fn run_build(
    db: Database,
    bus: EventBus,
    payloads: PayloadBuilderService,
    listener_config: red_cell_common::ListenerConfig,
    request: red_cell_common::operator::BuildPayloadRequestInfo,
    ecdh: Option<[u8; 32]>,
    task_id: String,
) {
    let builds = db.payload_builds();
    // 先置 running，界面据此区分排队与编译中。
    if let Err(error) = builds
        .update_status(&task_id, "running", None, None, None, None, None, &now_rfc3339())
        .await
    {
        warn!(job_id = %task_id, %error, "构建状态更新为 running 失败");
    }
    emit_payload_event(&bus, "running", &task_id);
    match payloads.build_payload(&listener_config, &request, ecdh, |_| {}).await {
        Ok(artifact) => {
            let size = i64_from_u64(usize_to_u64(artifact.bytes.len()));
            // 产物先落盘，再把路径与摘要写库：数据库不再保存几十 MB 的 BLOB。
            match store_artifact(&db, &task_id, &artifact.file_name, &artifact.bytes).await {
                Ok((path, sha256)) => {
                    if let Err(error) = builds
                        .mark_done_with_artifact(
                            &task_id,
                            &artifact.file_name,
                            &path,
                            &sha256,
                            size,
                            artifact.export_name.as_deref(),
                            &now_rfc3339(),
                        )
                        .await
                    {
                        warn!(job_id = %task_id, %error, "构建状态更新为 done 失败");
                    }
                    // 保留策略在落库之后执行；这里失败只影响磁盘占用，不影响本次构建结果。
                    prune_payload_artifacts(&db).await;
                    emit_payload_event(&bus, "done", &task_id);
                }
                Err(error) => {
                    // 落盘失败必须显式写成 error，不能让界面一直停在 running。
                    let message = format!("产物写入磁盘失败：{error}");
                    if let Err(inner) = builds
                        .update_status(
                            &task_id,
                            "error",
                            None,
                            None,
                            None,
                            Some(&message),
                            None,
                            &now_rfc3339(),
                        )
                        .await
                    {
                        warn!(job_id = %task_id, %inner, "构建状态更新为 error 失败");
                    }
                    emit_payload_event(&bus, "error", &task_id);
                }
            }
        }
        // 工具链缺失 / 编译失败都在这里收敛成字符串，交给界面展示。
        Err(error) => {
            let message = error.to_string();
            if let Err(inner) = builds
                .update_status(
                    &task_id,
                    "error",
                    None,
                    None,
                    None,
                    Some(&message),
                    None,
                    &now_rfc3339(),
                )
                .await
            {
                warn!(job_id = %task_id, %inner, "构建状态更新为 error 失败");
            }
            emit_payload_event(&bus, "error", &task_id);
        }
    }
}

/// 产物落盘入口：本库已有相同内容且文件仍在磁盘上时直接复用，不再写第二份。
///
/// 只在本库内复用（原因见 `artifact_path_by_sha`）；文件被人手工删掉时照常重写。
/// 复用失败（查库出错）不阻断构建，退回普通落盘。
async fn store_artifact(
    db: &Database,
    build_id: &str,
    file_name: &str,
    bytes: &[u8],
) -> std::io::Result<(String, String)> {
    let digest = smartlink_core::database::artifacts::sha256_hex(bytes);
    match db.payload_builds().artifact_path_by_sha(&digest).await {
        Ok(Some(path)) => {
            if tokio::fs::metadata(&path).await.is_ok() {
                return Ok((path, digest));
            }
        }
        Ok(None) => {}
        Err(error) => warn!(%error, "查询重复载荷产物失败，按普通落盘处理"),
    }
    db.artifact_store().store(build_id, file_name, bytes).await
}

/// 产物保留策略：`done` 只留最近 `PAYLOAD_ARTIFACT_KEEP` 份，超出的删文件并删行；
/// `stale` 只删文件、保留记录行（界面仍要能解释「这个产物为什么失效」）。
async fn prune_payload_artifacts(db: &Database) {
    let builds = db.payload_builds();
    let plan =
        match builds.plan_artifact_prune(PAYLOAD_ARTIFACT_KEEP, PAYLOAD_ARTIFACT_MAX_BYTES).await {
            Ok(plan) => plan,
            Err(error) => {
                warn!(%error, "计算载荷产物保留策略失败");
                return;
            }
        };
    let store = db.artifact_store();
    let now = now_rfc3339();
    // 超出保留数的 done 记录：文件与行一起删，避免只删一半。
    // 文件若被同库别的构建行共用（内容去重），只删行，把文件留给还在用的记录。
    for (id, path) in plan.expired {
        if let Some(path) = path {
            remove_artifact_file_if_unshared(&builds, &store, &path).await;
        }
        if let Err(error) = builds.delete(&id).await {
            warn!(%id, %error, "删除过期载荷记录失败");
        }
    }
    // stale 记录只删文件：行保留，路径置空，避免下次重复选中。
    for (id, path) in plan.stale {
        remove_artifact_file_if_unshared(&builds, &store, &path).await;
        if let Err(error) = builds.clear_artifact_storage(&id, &now).await {
            warn!(%id, %error, "清理失效载荷产物路径失败");
        }
    }
}

/// 只在本库没有任何别的构建行引用时删除产物文件。
///
/// 查引用失败按「还有人用」处理：宁可留下一个几十 MB 的文件，也不要删掉别人还在用的产物。
async fn remove_artifact_file_if_unshared(
    builds: &PayloadBuildRepository,
    store: &ArtifactStore,
    path: &str,
) {
    match builds.count_artifact_path_refs(path).await {
        Ok(refs) if refs <= 1 => store.remove(path).await,
        Ok(_) => {}
        Err(error) => warn!(%path, %error, "统计载荷产物引用失败，保留文件"),
    }
}

/// 强类型入口：查询构建任务状态。
pub(super) async fn job_typed(core: &Core, job_id: &str) -> Result<Value, ToolError> {
    let status = core.payload_job(job_id).await?;
    to_json_value(&status)
}

/// 查询构建任务状态：解析参数后调用强类型服务。
async fn job(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let job_id = param_str(params, "job_id")?;
    job_typed(core, job_id).await
}

/// 强类型入口：导入外部构建机产出的 Phantom ELF。
pub(super) async fn import_typed(
    core: &Core,
    listener: &str,
    artifact_base64: &str,
    name: Option<&str>,
) -> Result<Value, ToolError> {
    let summary = core.payload_import(listener, artifact_base64, name).await?;
    to_json_value(&summary)
}

/// 导入外部构建机产出的 Phantom ELF：解析参数后调用强类型服务。
async fn import(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let listener = param_str(params, "listener")?;
    let artifact_base64 = param_str(params, "artifact_base64")?;
    let name = param_opt_str(params, "name");
    import_typed(core, listener, artifact_base64, name).await
}

/// 读取已构建产物的原始字节（优先读磁盘并校验 SHA-256，旧库内联 BLOB 自动回退）。
///
/// 供 Tauri 命令直读落盘与 `payload.download` 共用，避免同进程内重复做 Base64 编解码。
pub(crate) async fn read_payload_bytes(core: &Core, id: &str) -> Result<Vec<u8>, ToolError> {
    match core.db.payload_builds().get(id).await {
        Ok(Some(mut record))
            if record.status == "done"
                && (record.artifact_path.is_some() || record.artifact.is_some()) =>
        {
            let store = core.db.artifact_store();
            let path = record.artifact_path.clone();
            // 新记录只读磁盘；尚未瘦身的旧记录才回退到内联 BLOB。
            let bytes = match path.as_deref() {
                Some(path) => match store.read(path).await {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        // 旧记录可能还有内联 BLOB；没有就说明产物真的丢了。
                        match record.artifact.take() {
                            Some(bytes) => bytes,
                            None => {
                                let message = format!("payload artifact file is missing: {path}");
                                // 顺手把记录降级：否则它会一直以「可下载」的样子留在列表里。
                                if let Err(mark_error) = core
                                    .db
                                    .payload_builds()
                                    .mark_artifact_lost(id, &message, &now_rfc3339())
                                    .await
                                {
                                    warn!(payload_id = %id, %mark_error, "标记载荷产物丢失失败");
                                }
                                return Err(ToolError::api("PAYLOAD_DOWNLOAD_FAILED", message));
                            }
                        }
                    }
                    Err(error) => {
                        return Err(ToolError::api(
                            "PAYLOAD_DOWNLOAD_FAILED",
                            format!("failed to read payload artifact '{path}': {error}"),
                        ));
                    }
                },
                None => record.artifact.take().unwrap_or_default(),
            };
            // 有摘要就校验：读到截断或篡改的文件时不把坏产物交给用户。
            if let Some(expected) = record.artifact_sha256.as_deref() {
                let actual = smartlink_core::database::artifacts::sha256_hex(&bytes);
                if actual != expected {
                    return Err(ToolError::api(
                        "PAYLOAD_ARTIFACT_CORRUPT",
                        format!(
                            "payload artifact digest mismatch: expected {expected}, got {actual}"
                        ),
                    ));
                }
            }
            Ok(bytes)
        }
        Ok(Some(record)) if record.status == "stale" => Err(ToolError::api(
            "PAYLOAD_STALE",
            format!(
                "payload '{id}' is stale — the listener config was updated after this payload was built; submit a new build request"
            ),
        )),
        Ok(Some(_)) => {
            Err(ToolError::not_found(format!("payload '{id}' is not yet built or build failed")))
        }
        Ok(None) => Err(ToolError::not_found(format!("payload '{id}' not found"))),
        Err(error) => Err(ToolError::api("PAYLOAD_DOWNLOAD_FAILED", error.to_string())),
    }
}

/// 强类型入口：下载产物，按旧会话协议回 base64 信封。
pub(super) async fn download_typed(core: &Core, id: &str) -> Result<Value, ToolError> {
    let envelope = core.payload_download(id).await?;
    to_json_value(&envelope)
}

/// 下载产物：解析参数后调用强类型服务，按旧会话协议回 base64 信封。
async fn download(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = param_str(params, "id")?;
    download_typed(core, id).await
}

/// 强类型入口：删除构建记录与产物。
pub(super) async fn delete_typed(core: &Core, id: &str) -> Result<Value, ToolError> {
    let deleted = core.payload_delete(id).await?;
    to_json_value(&deleted)
}

/// 删除构建记录与产物：解析参数后调用强类型服务。
async fn delete(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = param_str(params, "id")?;
    delete_typed(core, id).await
}

/// 强类型入口：导出 Phantom 的 Linux 构建脚本。
pub(super) async fn build_script_typed(core: &Core, listener: &str) -> Result<Value, ToolError> {
    let script = core.payload_build_script(listener).await?;
    to_json_value(&script)
}

/// 导出 Phantom 的 Linux 构建脚本：解析参数后调用强类型服务。
async fn build_script(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let listener = param_str(params, "listener")?;
    build_script_typed(core, listener).await
}

/// 强类型入口：清空构建缓存目录。
pub(super) async fn flush_cache_typed(core: &Core) -> Result<Value, ToolError> {
    let result = core.payload_cache_flush().await?;
    to_json_value(&result)
}

/// 清空构建缓存目录：调用强类型服务并序列化回执。
async fn flush_cache(core: &Core) -> Result<Value, ToolError> {
    flush_cache_typed(core).await
}

/// payload 域强类型服务：`Core` 直接暴露真实 Rust 类型，供 master 的 Tauri
/// 命令与会话命令适配层共同调用，业务规则只保留一份。
impl Core {
    /// 列出构建完成的载荷摘要。
    ///
    /// 仓储层已只返回 `done`，这里不再二次过滤，避免两处口径漂移。
    pub async fn payload_list(&self) -> Result<Vec<PayloadSummary>, ToolError> {
        let records = self
            .db
            .payload_builds()
            .list_summaries()
            .await
            .map_err(|e| ToolError::api("PAYLOAD_LIST_FAILED", e.to_string()))?;
        Ok(records
            .into_iter()
            .map(|record| PayloadSummary {
                id: record.id,
                name: record.name,
                arch: record.arch,
                format: record.format,
                listener: record.listener,
                built_at: record.created_at,
                size_bytes: record.size_bytes.map(to_u64),
            })
            .collect())
    }

    /// 提交构建任务：校验 → 查 listener → 落 pending 记录 → 后台编译。
    pub async fn payload_build(
        &self,
        listener: &str,
        arch: &str,
        format: &str,
        agent: Option<&str>,
        sleep: Option<u64>,
    ) -> Result<PayloadBuildAccepted, ToolError> {
        let agent = agent.unwrap_or(DEFAULT_AGENT_TYPE);
        // 校验顺序与旧实现一致：格式 → agent → 组合 → 架构。
        let havoc_format = cli_format_to_havoc(format).map_err(ToolError::invalid)?;
        let agent_type = normalize_agent_type(agent).map_err(ToolError::invalid)?;
        // Phantom / Specter 是 Rust agent，构建流水线只产出 exe。
        if matches!(agent_type, "Phantom" | "Specter") && format != "exe" {
            return Err(ToolError::invalid(format!(
                "agent '{agent_type}' only supports format 'exe'; got '{format}'"
            )));
        }
        if !matches!(arch, "x64" | "x86") {
            return Err(ToolError::invalid(format!(
                "unsupported architecture '{arch}': expected x64 or x86"
            )));
        }
        // listener 必须真实存在；数据库异常与「不存在」分开报，便于定位。
        let summary =
            listener_summary(self, listener, "PAYLOAD_BUILD_LISTENER_LOOKUP_FAILED").await?;
        let job_id = next_task_id();
        let now = now_rfc3339();
        let record = PayloadBuildRecord {
            id: job_id.clone(),
            status: "pending".to_owned(),
            name: String::new(),
            arch: arch.to_owned(),
            format: format.to_owned(),
            listener: listener.to_owned(),
            agent_type: agent_type.to_owned(),
            sleep_secs: sleep.map(i64_from_u64),
            artifact: None,
            // 待构建记录还没有产物，路径与摘要都为空。
            artifact_path: None,
            artifact_sha256: None,
            size_bytes: None,
            error: None,
            export_name: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.db
            .payload_builds()
            .create(&record)
            .await
            .map_err(|e| ToolError::api("PAYLOAD_BUILD_CREATE_FAILED", e.to_string()))?;
        // Archon / Phantom / Specter 在非 legacy HTTP listener 上必须注入 ECDH 公钥。
        let ecdh = ecdh_pub_key_for_archon_build(agent_type, &summary.config, listener, &self.db)
            .await
            .map_err(|m| ToolError::api("ECDH_KEYPAIR_LOAD_FAILED", m))?;
        // 只把请求里显式给出的 sleep 写进 config，其余交给 profile 默认值。
        let mut config_map = Map::new();
        if let Some(secs) = sleep {
            config_map.insert("Sleep".to_owned(), json!(secs));
        }
        let request = red_cell_common::operator::BuildPayloadRequestInfo {
            agent_type: agent_type.to_owned(),
            listener: listener.to_owned(),
            arch: arch.to_owned(),
            format: havoc_format.to_owned(),
            config: Value::Object(config_map).to_string(),
        };
        // 后台编译：成功失败都写回任务记录并通过事件总线即时通知前端；工具链缺失同样落 error，不 panic。
        tokio::spawn(run_build(
            self.db.clone(),
            self.bus.clone(),
            self.payloads.clone(),
            summary.config,
            request,
            ecdh,
            job_id.clone(),
        ));
        // Specter 的 AMSI/ETW 方式已在构建期固定为 hwbp，这里不再接收界面参数。
        info!(job_id = %job_id, %listener, agent_type, "已提交 payload 构建任务");
        Ok(PayloadBuildAccepted { job_id })
    }

    /// 查询构建任务状态；字段与旧 REST 的任务响应一致。
    pub async fn payload_job(&self, job_id: &str) -> Result<PayloadJobStatus, ToolError> {
        let record = self
            .db
            .payload_builds()
            .get_summary(job_id)
            .await
            .map_err(|e| ToolError::api("PAYLOAD_JOB_FETCH_FAILED", e.to_string()))?
            .ok_or_else(|| ToolError::not_found(format!("build job '{job_id}' not found")))?;
        let payload_id = (record.status == "done").then(|| record.id.clone());
        Ok(PayloadJobStatus {
            job_id: record.id,
            status: record.status,
            agent_type: record.agent_type,
            payload_id,
            size_bytes: record.size_bytes.map(to_u64),
            error: record.error,
            export_name: record.export_name,
        })
    }

    /// 当前主机能力：Phantom 是否可构建 + 平台标识。
    pub fn payload_capabilities(&self) -> PayloadCapabilities {
        capabilities()
    }

    /// 导入外部构建机产出的 Phantom ELF。
    pub async fn payload_import(
        &self,
        listener: &str,
        artifact_base64: &str,
        name: Option<&str>,
    ) -> Result<PayloadImportSummary, ToolError> {
        // 记录必须绑定真实 listener，否则产物永远无法下载。
        listener_summary(self, listener, "PAYLOAD_IMPORT_LISTENER_LOOKUP_FAILED").await?;
        let encoded = artifact_base64.trim();
        if encoded.is_empty() {
            return Err(ToolError::invalid("artifact_base64 must not be empty"));
        }
        let artifact = BASE64
            .decode(encoded)
            .map_err(|e| ToolError::invalid(format!("artifact_base64 is not valid base64: {e}")))?;
        if artifact.is_empty() {
            return Err(ToolError::invalid("decoded artifact is empty"));
        }
        // dispatch 的输入本身就是 base64，因此解码后立即比对导入大小上限。
        let size_bytes = usize_to_u64(artifact.len());
        let limit = super::PAYLOAD_IMPORT_MAX_BYTES;
        if size_bytes > limit {
            return Err(ToolError::api(
                "PAYLOAD_TOO_LARGE",
                format!("artifact is {size_bytes} bytes; the import limit is {limit} bytes"),
            ));
        }
        if !artifact.starts_with(&ELF_MAGIC) {
            return Err(ToolError::invalid("artifact is not an ELF file (missing 0x7F ELF magic)"));
        }
        // 用 get() 取 e_machine 两字节，任何输入都不会触发下标越界。
        let machine = artifact
            .get(ELF_E_MACHINE_OFFSET..ELF_HEADER_MIN_LEN)
            .and_then(|h| <[u8; 2]>::try_from(h).ok())
            .map(u16::from_le_bytes)
            .ok_or_else(|| {
                ToolError::invalid("artifact is too short to contain an ELF64 header")
            })?;
        if machine != ELF_MACHINE_X86_64 {
            return Err(ToolError::invalid(format!(
                "artifact ELF machine is 0x{machine:04X}; Phantom requires x86-64 (0x{ELF_MACHINE_X86_64:04X})"
            )));
        }
        // 只取路径最后一段并清洗；前缀用于界面识别 agent。
        let name = match name.map(str::trim).filter(|v| !v.is_empty()) {
            Some(raw) => sanitize_filename(raw.rsplit(['/', '\\']).next().unwrap_or(raw)),
            None => PHANTOM_IMPORT_DEFAULT_NAME.to_owned(),
        };
        if !name.to_ascii_lowercase().starts_with("phantom") {
            return Err(ToolError::invalid(
                "payload name must start with 'phantom' so the UI can identify the agent",
            ));
        }
        let payload_id = next_task_id();
        let now = now_rfc3339();
        // 导入的 ELF 同样先落盘；数据库只留路径与摘要。
        let (artifact_path, artifact_sha256) =
            store_artifact(&self.db, &payload_id, &name, &artifact).await.map_err(|e| {
                ToolError::api("PAYLOAD_IMPORT_FAILED", format!("产物写入磁盘失败：{e}"))
            })?;
        let record = PayloadBuildRecord {
            id: payload_id.clone(),
            status: "done".to_owned(),
            name: name.clone(),
            arch: PHANTOM_IMPORT_ARCH.to_owned(),
            format: PHANTOM_IMPORT_FORMAT.to_owned(),
            listener: listener.to_owned(),
            agent_type: PHANTOM_IMPORT_AGENT.to_owned(),
            sleep_secs: None,
            // 产物已落盘，数据库只留路径与摘要；`artifact` 列显式置空。
            artifact: None,
            artifact_path: Some(artifact_path),
            artifact_sha256: Some(artifact_sha256),
            size_bytes: Some(i64_from_u64(size_bytes)),
            error: None,
            export_name: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.db
            .payload_builds()
            .create(&record)
            .await
            .map_err(|e| ToolError::api("PAYLOAD_IMPORT_FAILED", e.to_string()))?;
        info!(payload_id = %payload_id, %listener, size_bytes, "已导入 Phantom 载荷");
        emit_payload_event(&self.bus, "imported", &payload_id);
        Ok(PayloadImportSummary { payload_id, name, size_bytes })
    }

    /// 下载产物：优先读磁盘，旧库里只有内联 BLOB 的记录回退到 BLOB，返回 base64 信封。
    pub async fn payload_download(&self, id: &str) -> Result<PayloadDownloadEnvelope, ToolError> {
        let bytes = read_payload_bytes(self, id).await?;
        Ok(PayloadDownloadEnvelope { encoding: "base64", data: BASE64.encode(bytes) })
    }

    /// 删除构建记录与产物；旧 REST 返回 204，这里用 `{"deleted":true}` 表达。
    pub async fn payload_delete(&self, id: &str) -> Result<PayloadDeleted, ToolError> {
        // 先只取磁盘路径（不读 BLOB），删行成功后再删文件，避免留下孤儿行。
        let path = match self.db.payload_builds().artifact_path_for(id).await {
            Ok(Some(path)) => path,
            Ok(None) => return Err(ToolError::not_found(format!("payload '{id}' not found"))),
            Err(error) => {
                return Err(ToolError::api("PAYLOAD_DELETE_FAILED", error.to_string()));
            }
        };
        match self.db.payload_builds().delete(id).await {
            Ok(true) => {
                // 行删掉后再看文件：同内容被别的构建行复用时只删行，不动共用文件。
                if let Some(path) = path {
                    match self.db.payload_builds().count_artifact_path_refs(&path).await {
                        Ok(0) => self.db.artifact_store().remove(&path).await,
                        Ok(_) => {}
                        Err(error) => warn!(%path, %error, "统计载荷产物引用失败，保留文件"),
                    }
                }
                emit_payload_event(&self.bus, "deleted", id);
                Ok(PayloadDeleted { deleted: true })
            }
            // 查询与删除之间可能被并发删除，保持幂等 404。
            Ok(false) => Err(ToolError::not_found(format!("payload '{id}' not found"))),
            Err(error) => Err(ToolError::api("PAYLOAD_DELETE_FAILED", error.to_string())),
        }
    }

    /// 导出 Phantom 的 Linux 构建脚本（含当前 listener 的回连参数）。
    pub async fn payload_build_script(
        &self,
        listener: &str,
    ) -> Result<PayloadBuildScript, ToolError> {
        let summary =
            listener_summary(self, listener, "PAYLOAD_BUILD_SCRIPT_LISTENER_LOOKUP_FAILED").await?;
        // 与正常构建共用同一取键逻辑；数据库异常必须显式失败，不能少注入 ECDH。
        let ecdh = ecdh_pub_key_for_archon_build("Phantom", &summary.config, listener, &self.db)
            .await
            .map_err(|m| ToolError::api("ECDH_KEYPAIR_LOAD_FAILED", m))?;
        let env_vars = match rust_agent_build_env(
            &summary.config,
            PHANTOM_BUILD_ENV_PREFIX,
            &self.cfg.demon,
            ecdh,
        )
        .await
        {
            Ok(vars) => vars,
            // 非 HTTP listener 无法提供 Phantom 所需的回调地址，属于请求不适用。
            Err(PayloadBuildError::InvalidRequest { message }) => {
                return Err(ToolError::api("UNSUPPORTED_LISTENER", message));
            }
            Err(error) => return Err(ToolError::api("BUILD_SCRIPT_FAILED", error.to_string())),
        };
        let script = render_phantom_build_script(listener, &env_vars, ecdh.is_some());
        let filename = build_script_filename(listener);
        info!(
            %listener,
            ecdh = ecdh.is_some(),
            env_count = env_vars.len(),
            "已导出 Phantom 构建脚本"
        );
        Ok(PayloadBuildScript { script, filename })
    }

    /// 清空构建缓存目录，返回删除的文件条数。
    ///
    /// 缓存是纯派生数据：清空后下一次构建会重新编译，不影响已入库的载荷记录。
    pub async fn payload_cache_flush(&self) -> Result<PayloadCacheFlush, ToolError> {
        let flushed = self.payloads.cache().flush().await.map_err(|error| {
            ToolError::api("PAYLOAD_CACHE_FLUSH_FAILED", format!("清空 payload 缓存失败：{error}"))
        })?;
        info!(flushed, "payload 缓存已清空");
        Ok(PayloadCacheFlush { flushed })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 五种 CLI 短名（含完整写法别名）严格映射到 Havoc 构建器的长名。
    #[test]
    fn cli_format_to_havoc_maps_known_short_names() {
        assert_eq!(cli_format_to_havoc("exe").unwrap(), "Windows Exe");
        assert_eq!(cli_format_to_havoc("dll").unwrap(), "Windows Dll");
        assert_eq!(cli_format_to_havoc("bin").unwrap(), "Windows Shellcode");
        // stager 与裸 shellcode 的短名 / 完整名都必须落到 core 认识的长名
        assert_eq!(cli_format_to_havoc("staged").unwrap(), "Windows Shellcode Staged");
        assert_eq!(cli_format_to_havoc("staged-shellcode").unwrap(), "Windows Shellcode Staged");
        assert_eq!(cli_format_to_havoc("raw").unwrap(), "Windows Raw Shellcode");
        assert_eq!(cli_format_to_havoc("raw-shellcode").unwrap(), "Windows Raw Shellcode");
    }

    /// 大小写变体、带空白与未知后缀都算参数错误，并在消息里回显原值。
    #[test]
    fn cli_format_to_havoc_rejects_unknown_values() {
        for raw in ["EXE", "exe ", "sh", "elf"] {
            let error = cli_format_to_havoc(raw).unwrap_err();
            assert!(error.contains(raw), "错误消息应回显原值 {raw:?}: {error}");
            assert!(error.contains("expected exe, dll, bin, staged, or raw"), "{error}");
        }
    }

    /// agent 名大小写不敏感，统一归一化成 PascalCase。
    #[test]
    fn normalize_agent_type_is_case_insensitive() {
        assert_eq!(normalize_agent_type("Archon").unwrap(), "Archon");
        assert_eq!(normalize_agent_type("phantom").unwrap(), "Phantom");
        assert_eq!(normalize_agent_type("SPECTER").unwrap(), "Specter");
    }

    /// 未知 agent（含已下线的 demon）报错时统一用小写值，避免同一输入出现两种写法。
    #[test]
    fn normalize_agent_type_rejects_unknown_values() {
        let error = normalize_agent_type("Ghost").unwrap_err();
        assert!(error.contains("'ghost'"), "{error}");
        assert!(error.contains("expected specter, phantom, or archon"), "{error}");
        assert!(normalize_agent_type("demon").is_err());
    }

    /// 白名单内的字符原样保留，空格、括号与常见符号不会被清洗掉。
    #[test]
    fn sanitize_filename_keeps_whitelisted_chars() {
        let raw = "report_01 (final) [v2].bin";
        assert_eq!(sanitize_filename(raw), raw);
        let symbols = "a+b#c%d~e!f$g@h^i&j'k,l=m";
        assert_eq!(sanitize_filename(symbols), symbols);
    }

    /// 路径分隔符、引号、冒号、分号与控制字符一律替换成下划线。
    #[test]
    fn sanitize_filename_replaces_dangerous_characters() {
        assert_eq!(sanitize_filename("..\\..\\evil.exe"), ".._.._evil.exe");
        assert_eq!(sanitize_filename("a/b:c\"d;e"), "a_b_c_d_e");
        assert_eq!(sanitize_filename("line\nbreak\ttab"), "line_break_tab");
    }

    /// 先裁剪首尾空白，再按字符截断；超出上限的部分直接丢弃。
    #[test]
    fn sanitize_filename_trims_and_caps_length() {
        assert_eq!(sanitize_filename("   payload.exe   "), "payload.exe");
        let long = "a".repeat(MAX_FILENAME_LEN + 72);
        let cleaned = sanitize_filename(&long);
        assert_eq!(cleaned.chars().count(), MAX_FILENAME_LEN);
        assert!(cleaned.chars().all(|ch| ch == 'a'));
    }

    /// 纯点文件名（"." / ".."）在文件系统里有特殊含义，清洗后直接清空。
    #[test]
    fn sanitize_filename_drops_dot_only_names() {
        for raw in [".", "..", "...."] {
            assert!(sanitize_filename(raw).is_empty(), "{raw:?} 应被清空");
        }
    }

    /// 非 ASCII 字符落成下划线，避免跨平台文件名编码歧义。
    #[test]
    fn sanitize_filename_replaces_non_ascii() {
        assert_eq!(sanitize_filename("载荷.exe"), "__.exe");
    }

    /// 数值转换在越界时饱和，任何输入都不 panic。
    #[test]
    fn numeric_helpers_saturate_instead_of_panicking() {
        assert_eq!(to_u64(0), 0);
        assert_eq!(to_u64(42), 42);
        assert_eq!(to_u64(-1), u64::MAX);
        assert_eq!(i64_from_u64(0), 0);
        assert_eq!(i64_from_u64(i64::MAX as u64), i64::MAX);
        assert_eq!(i64_from_u64(u64::MAX), i64::MAX);
        assert_eq!(usize_to_u64(42), 42);
        assert_eq!(usize_to_u64(usize::MAX), usize::MAX as u64);
    }

    /// 必填参数只接受字符串；缺键与非字符串都报 INVALID_ARGS 并点名键。
    #[test]
    fn param_str_requires_a_string_value() {
        let params = json!({ "id": 7, "name": "  payload  " });
        assert_eq!(param_str(&params, "name").unwrap(), "  payload  ");
        for key in ["id", "missing"] {
            let error = param_str(&params, key).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
            assert!(error.message.contains(key), "{error:?}");
        }
    }

    /// 可选参数只在字段存在且为字符串时返回值。
    #[test]
    fn param_opt_str_ignores_missing_and_non_string_values() {
        let params = json!({ "agent": "phantom", "sleep": 5, "empty": null });
        assert_eq!(param_opt_str(&params, "agent"), Some("phantom"));
        assert_eq!(param_opt_str(&params, "sleep"), None);
        assert_eq!(param_opt_str(&params, "empty"), None);
        assert_eq!(param_opt_str(&params, "missing"), None);
    }

    /// 能力查询返回当前平台标识，可构建标志只由宿主决定。
    #[test]
    fn capabilities_reports_current_platform() {
        let caps = capabilities();
        assert_eq!(caps.platform, std::env::consts::OS);
        let serialized = to_json_value(&caps).expect("能力回执必须可序列化");
        assert_eq!(serialized["platform"], json!(std::env::consts::OS));
        assert!(serialized["phantom_buildable"].is_boolean());
        assert_eq!(serialized.as_object().map(serde_json::Map::len), Some(2));
    }

    /// 任务状态只在实际有导出名时才带 `export_name`，其余键始终出现。
    #[test]
    fn job_status_serialization_matches_legacy_shape() {
        let status = PayloadJobStatus {
            job_id: "job-1".to_owned(),
            status: "done".to_owned(),
            agent_type: "Specter".to_owned(),
            payload_id: Some("job-1".to_owned()),
            size_bytes: Some(128),
            error: None,
            export_name: None,
        };
        let without_export = to_json_value(&status).expect("状态必须可序列化");
        assert_eq!(
            without_export,
            json!({
                "job_id": "job-1",
                "status": "done",
                "agent_type": "Specter",
                "payload_id": "job-1",
                "size_bytes": 128,
                "error": null,
            })
        );

        let with_export =
            PayloadJobStatus { export_name: Some("ReflectiveLoader".to_owned()), ..status };
        let serialized = to_json_value(&with_export).expect("状态必须可序列化");
        assert_eq!(serialized["export_name"], json!("ReflectiveLoader"));
    }

    /// 旧 JSON 路由仍可命中能力查询，返回形状与强类型结构一致。
    #[tokio::test]
    async fn handle_capabilities_matches_typed_shape() {
        let core = Core::new_for_test().await;
        let value = handle(&core, "payload.capabilities", &json!({}))
            .await
            .expect("payload.capabilities 必须命中")
            .expect("payload.capabilities 必须成功");
        assert_eq!(value["platform"], json!(std::env::consts::OS));
        assert!(value["phantom_buildable"].is_boolean());
    }

    /// 未知命令必须交回上层继续匹配，不产生错误结果。
    #[tokio::test]
    async fn handle_returns_none_for_unknown_command() {
        let core = Core::new_for_test().await;
        assert!(handle(&core, "payload.nope", &json!({})).await.is_none());
    }

    /// 空库上的载荷列表返回裸数组，与旧 REST 形状一致。
    #[tokio::test]
    async fn handle_list_returns_empty_array_on_fresh_database() {
        let core = Core::new_for_test().await;
        let value = handle(&core, "payload.list", &json!({}))
            .await
            .expect("payload.list 必须命中")
            .expect("payload.list 必须成功");
        assert_eq!(value, json!([]));
    }

    /// 载荷状态广播必须走 EventCode::Gate 并携带状态标签与任务 ID，供前端即时刷新。
    #[tokio::test]
    async fn emit_payload_event_broadcasts_gate_status_message() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        emit_payload_event(&bus, "done", "job-99");
        let received = rx.recv().await.expect("must receive payload build event");
        match &received {
            AppEvent::BuildPayloadMessage(msg) => {
                assert_eq!(
                    serde_json::to_value(&received).expect("serialize")["Head"]["Event"],
                    json!(5)
                );
                assert_eq!(msg.meta.user, PAYLOAD_EVENT_USER);
                assert_eq!(msg.info.message_type, "done");
                assert_eq!(msg.info.message, "job-99");
            }
            other => panic!("expected BuildPayloadMessage, got {other:?}"),
        }
    }
}
