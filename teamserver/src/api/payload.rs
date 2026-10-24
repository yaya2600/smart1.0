//! Payload build, download, cache management, and webhook-stats REST handlers.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::TeamserverState;
use crate::listeners::ListenerManagerError;
use crate::payload_builder::ecdh::ecdh_pub_key_for_archon_build;
use crate::{
    AuditResultStatus, AuditWebhookNotifier, AuthorizationError, PayloadBuildRecord, audit_details,
    authorize_listener_access, parameter_object,
};

use super::{
    AdminApiAccess, ApiErrorBody, ReadApiAccess, TaskAgentApiAccess, json_error_response,
    now_rfc3339, record_audit_entry,
};

// ── 载荷导入常量 ──────────────────────────────────────────────────────────────

/// 导入 Phantom 产物时允许的最大字节数（64 MiB）。
/// 导入请求体是 base64（约 1.34 倍膨胀），64 MiB 对应约 86 MiB JSON，
/// 仍在 API 全局 100 MiB 请求体上限内，不会先被 Axum 截断。
const PAYLOAD_IMPORT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// ELF 文件头魔数：0x7F、'E'、'L'、'F'。
const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];

/// ELF64 头里 e_machine 字段的起始偏移（字节）。
const ELF_E_MACHINE_OFFSET: usize = 18;

/// 读取 e_machine 所需的最小文件长度：偏移 18 起 2 字节（小端 u16）。
const ELF_HEADER_MIN_LEN: usize = ELF_E_MACHINE_OFFSET + 2;

/// ELF e_machine 取值 EM_X86_64：Phantom 只支持 64 位 x86。
const ELF_MACHINE_X86_64: u16 = 0x3E;

/// 导入载荷固定格式：Phantom 产物是 Linux ELF。
const PHANTOM_IMPORT_FORMAT: &str = "elf";

/// 导入载荷固定架构：Phantom 只支持 x64。
const PHANTOM_IMPORT_ARCH: &str = "x64";

/// 导入 Agent 的规范名，与构建记录里的 agent_type 保持一致。
const PHANTOM_IMPORT_AGENT: &str = "Phantom";

/// 未指定文件名时使用的默认名；前缀让界面能识别出 Phantom。
const PHANTOM_IMPORT_DEFAULT_NAME: &str = "phantom.x64.elf";

// ── Webhook stats ─────────────────────────────────────────────────────────────

/// Delivery statistics for the Discord outbound webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct DiscordWebhookStats {
    /// Total number of permanent delivery failures (all retry attempts exhausted).
    failures: u64,
}

/// Aggregated outbound webhook delivery statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct WebhookStats {
    /// Discord webhook stats, or `null` when Discord is not configured.
    discord: Option<DiscordWebhookStats>,
}

#[utoipa::path(
    get,
    path = "/webhooks/stats",
    context_path = "/api/v1",
    tag = "webhooks",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "Outbound webhook delivery statistics", body = WebhookStats),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
    )
)]
pub(super) async fn get_webhook_stats(
    State(webhooks): State<AuditWebhookNotifier>,
    _identity: ReadApiAccess,
) -> Json<WebhookStats> {
    let discord = if webhooks.is_enabled() {
        Some(DiscordWebhookStats { failures: webhooks.discord_failure_count() })
    } else {
        None
    };

    Json(WebhookStats { discord })
}

// ── Payload DTOs ──────────────────────────────────────────────────────────────

/// Summary returned by `GET /payloads` for each completed build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub(super) struct PayloadSummary {
    /// Unique build/payload identifier.
    id: String,
    /// Display name of the payload (e.g. `"demon.x64.exe"`).
    name: String,
    /// Target CPU architecture.
    arch: String,
    /// File format: `"exe"`, `"dll"`, or `"bin"`.
    format: String,
    /// RFC 3339 build timestamp.
    built_at: String,
    /// Artifact size in bytes, if available.
    size_bytes: Option<u64>,
}

/// Request body for `POST /payloads/build`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub(super) struct PayloadBuildRequest {
    /// Name of the listener to embed in the payload.
    listener: String,
    /// Target CPU architecture (`"x64"` or `"x86"`).
    arch: String,
    /// Desired output format: `"exe"`, `"dll"`, or `"bin"`.
    format: String,
    /// Agent type to build: `"demon"`, `"archon"`, `"phantom"`, or `"specter"`.
    /// Defaults to `"demon"` when omitted.
    #[serde(default = "default_agent_type")]
    agent: String,
    /// Optional agent sleep interval in seconds.
    sleep: Option<u64>,
    /// AMSI/ETW bypass mode: `"hwbp"` (hardware breakpoints), `"patch"` (memory
    /// patch), or `"none"`.  When omitted, the profile default is used.
    amsi_etw: Option<String>,
}

fn default_agent_type() -> String {
    "demon".to_owned()
}

/// `POST /payloads/import` 的请求体。
///
/// 只接受在 Linux 构建机上编译好的 Phantom ELF；teamserver 不重新编译，
/// 只负责落库、授权、列表展示与下载。
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub(super) struct PayloadImportRequest {
    /// 该产物编译时使用的监听器名。
    listener: String,
    /// 可选的显示/下载文件名；服务端会清洗并校验前缀。
    name: Option<String>,
    /// 原始 ELF 文件的 base64 文本。
    artifact_base64: String,
}

/// `POST /payloads/import` 的成功响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct PayloadImportResponse {
    /// teamserver 分配的载荷标识，可直接用于下载与删除。
    payload_id: String,
    /// 落库后的最终文件名。
    name: String,
    /// 产物字节数。
    size_bytes: u64,
}

/// Response returned by `POST /payloads/build`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(super) struct PayloadBuildSubmitResponse {
    /// Server-assigned build job identifier.
    job_id: String,
}

/// Response returned by `GET /payloads/jobs/{job_id}`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(super) struct PayloadJobStatus {
    /// Build job identifier.
    job_id: String,
    /// Current status: `"pending"`, `"running"`, `"done"`, or `"error"`.
    status: String,
    /// Agent type that was requested for this build (e.g. `"Demon"`, `"Phantom"`).
    agent_type: String,
    /// Payload identifier (set when status is `"done"`).
    payload_id: Option<String>,
    /// Artifact size in bytes (set when status is `"done"`).
    size_bytes: Option<u64>,
    /// Error message (set when status is `"error"`).
    error: Option<String>,
    /// For Archon DLL/ReflectiveDll builds: the randomized export function name.
    /// `null` for all other payload types.
    #[serde(skip_serializing_if = "Option::is_none")]
    export_name: Option<String>,
}

/// Response returned after flushing the payload build artifact cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct FlushPayloadCacheResponse {
    /// Number of cache entries removed.
    flushed: u64,
}

/// 当前 teamserver 主机可用的载荷构建能力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct PayloadCapabilities {
    /// Phantom 能否在当前主机上构建；非 Linux 主机固定为 false。
    phantom_buildable: bool,
    /// teamserver 所在操作系统标识（windows / linux / macos）。
    platform: String,
}

// ── Private helpers ───────────────────────────────────────────────────────────

/// Convert an [`AuthorizationError`] into a JSON [`Response`] so payload handlers
/// that already return `Response` can surface ACL denials without rewriting
/// their signatures.
fn authorization_error_to_response(err: AuthorizationError) -> Response {
    err.into_response()
}

/// Map CLI-style format names to Havoc builder format strings.
pub(super) fn cli_format_to_havoc(format: &str) -> Result<&'static str, String> {
    match format {
        "exe" => Ok("Windows Exe"),
        "dll" => Ok("Windows Dll"),
        "bin" => Ok("Windows Shellcode"),
        other => Err(format!("unsupported format '{other}': expected exe, dll, or bin")),
    }
}

/// Normalize a CLI agent type string (case-insensitive) to the canonical
/// PascalCase name expected by the payload builder.
///
/// Returns `Err` with a user-facing message for unrecognised values.
pub(super) fn normalize_agent_type(agent: &str) -> Result<&'static str, String> {
    match agent.to_lowercase().as_str() {
        "demon" => Ok("Demon"),
        "archon" => Ok("Archon"),
        "phantom" => Ok("Phantom"),
        "specter" => Ok("Specter"),
        other => Err(format!(
            "unsupported agent type '{other}': expected demon, archon, phantom, or specter"
        )),
    }
}

/// Validate that the requested format is supported for the given agent type.
///
/// Phantom and Specter are Rust agents with a fixed build pipeline that always
/// produces a single executable output regardless of the `format` field.
/// Accepting `dll` or `bin` for those agents would silently build an exe while
/// returning a successful response, misleading callers.  Demon and Archon use
/// the Havoc C/ASM toolchain and support all three output classes.
///
/// `agent_type` must already be normalised to PascalCase (i.e. the output of
/// [`normalize_agent_type`]).  `format` is the CLI short form (`"exe"`, `"dll"`,
/// or `"bin"`).
///
/// Returns `Err` with a user-facing message when the combination is unsupported.
pub(super) fn validate_agent_format_combination(
    agent_type: &str,
    format: &str,
) -> Result<(), String> {
    match agent_type {
        // Rust agents have a single fixed output format (exe).
        "Phantom" | "Specter" if format != "exe" => {
            Err(format!("agent '{agent_type}' only supports format 'exe'; got '{format}'"))
        }
        _ => Ok(()),
    }
}

// ── Payload handlers ──────────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/payloads/capabilities",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "Payload build capabilities for the current teamserver host", body = PayloadCapabilities),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
    )
)]
pub(super) async fn get_payload_capabilities(
    _identity: ReadApiAccess,
) -> Json<PayloadCapabilities> {
    Json(PayloadCapabilities {
        // 与真正的构建入口共用同一判断，避免界面放行后提交才失败。
        phantom_buildable: crate::payload_builder::phantom_build_supported_on_current_host(),
        platform: std::env::consts::OS.to_owned(),
    })
}

#[utoipa::path(
    get,
    path = "/payloads",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "List of completed payload builds", body = Vec<PayloadSummary>),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
    )
)]
pub(super) async fn list_payloads(
    State(state): State<TeamserverState>,
    identity: ReadApiAccess,
) -> Response {
    match state.database.payload_builds().list_summaries().await {
        Ok(records) => {
            let mut summaries = Vec::with_capacity(records.len());
            for r in records {
                if r.status != "done" {
                    continue;
                }
                match state
                    .database
                    .listener_access()
                    .operator_may_use_listener(&identity.key_id, &r.listener)
                    .await
                {
                    Ok(true) => summaries.push(PayloadSummary {
                        id: r.id,
                        name: r.name,
                        arch: r.arch,
                        format: r.format,
                        built_at: r.created_at,
                        size_bytes: r.size_bytes.map(|s| s as u64),
                    }),
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(
                            operator = %identity.key_id,
                            listener = %r.listener,
                            %err,
                            "listener access check failed during list_payloads; hiding record"
                        );
                    }
                }
            }
            Json(summaries).into_response()
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to list payload builds");
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payload_list_failed",
                err.to_string(),
            )
        }
    }
}

#[utoipa::path(
    post,
    path = "/payloads/build",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    request_body = PayloadBuildRequest,
    responses(
        (status = 202, description = "Build job submitted", body = PayloadBuildSubmitResponse),
        (status = 400, description = "Invalid build request", body = ApiErrorBody),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 404, description = "Listener not found", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
        (status = 500, description = "Internal server error during listener lookup or build", body = ApiErrorBody),
    )
)]
pub(super) async fn submit_payload_build(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Json(request): Json<PayloadBuildRequest>,
) -> Response {
    // Enforce the per-listener operator allow-list before kicking off a build so
    // an operator restricted to listener A cannot produce payloads for listener B.
    if let Err(err) =
        authorize_listener_access(&state.database, &identity.key_id, &request.listener).await
    {
        return authorization_error_to_response(err);
    }

    // Validate format.
    let havoc_format = match cli_format_to_havoc(&request.format) {
        Ok(f) => f,
        Err(msg) => {
            return json_error_response(StatusCode::BAD_REQUEST, "invalid_format", msg);
        }
    };

    // Validate and normalise agent type.
    let agent_type = match normalize_agent_type(&request.agent) {
        Ok(a) => a,
        Err(msg) => {
            return json_error_response(StatusCode::BAD_REQUEST, "invalid_agent_type", msg);
        }
    };

    // Validate that the agent/format combination is supported.
    if let Err(msg) = validate_agent_format_combination(agent_type, &request.format) {
        return json_error_response(StatusCode::BAD_REQUEST, "unsupported_agent_format", msg);
    }

    // Validate architecture.
    if !matches!(request.arch.as_str(), "x64" | "x86") {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_arch",
            format!("unsupported architecture '{}': expected x64 or x86", request.arch),
        );
    }

    // Validate amsi_etw bypass mode.
    if let Some(ref mode) = request.amsi_etw {
        if !matches!(mode.as_str(), "hwbp" | "patch" | "none") {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_amsi_etw",
                format!("invalid amsi_etw value '{}': expected hwbp, patch, or none", mode),
            );
        }
    }

    // Look up the listener.
    let listener_summary = match state.listeners.summary(&request.listener).await {
        Ok(s) => s,
        Err(ListenerManagerError::ListenerNotFound { .. }) => {
            return json_error_response(
                StatusCode::NOT_FOUND,
                "listener_not_found",
                format!("listener '{}' not found", request.listener),
            );
        }
        Err(err) => {
            tracing::error!(listener = %request.listener, error = %err, "listener lookup failed during payload build");
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payload_build_listener_lookup_failed",
                format!("failed to look up listener '{}': {err}", request.listener),
            );
        }
    };

    let job_id = Uuid::new_v4().to_string();
    let now = now_rfc3339();

    let record = PayloadBuildRecord {
        id: job_id.clone(),
        status: "pending".to_owned(),
        name: String::new(),
        arch: request.arch.clone(),
        format: request.format.clone(),
        listener: request.listener.clone(),
        agent_type: agent_type.to_owned(),
        sleep_secs: request.sleep.map(|s| i64::try_from(s).unwrap_or(i64::MAX)),
        artifact: None,
        size_bytes: None,
        error: None,
        export_name: None,
        created_at: now.clone(),
        updated_at: now,
    };

    if let Err(err) = state.database.payload_builds().create(&record).await {
        tracing::error!(error = %err, "failed to create payload build record");
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "payload_build_create_failed",
            err.to_string(),
        );
    }

    // For Archon builds on a non-legacy listener, load the ECDH public key so
    // the compiler can embed it in the binary.  A DB error here is fatal: we
    // must not silently fall back to plaintext key exchange.
    let ecdh_pub_key = match ecdh_pub_key_for_archon_build(
        agent_type,
        &listener_summary.config,
        &request.listener,
        &state.database,
    )
    .await
    {
        Ok(key) => key,
        Err(msg) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "ecdh_keypair_load_failed",
                msg,
            );
        }
    };

    // Spawn the background build task.
    let db = state.database.clone();
    let payload_builder = state.payload_builder.clone();
    let webhooks = state.webhooks.clone();
    let actor = identity.key_id.clone();
    let listener_config = listener_summary.config.clone();
    let listener_name = request.listener.clone();
    let arch = request.arch.clone();
    let format_cli = request.format.clone();
    let build_job_id = job_id.clone();

    let mut config_map = serde_json::Map::new();
    if let Some(s) = request.sleep {
        config_map.insert("Sleep".to_owned(), serde_json::json!(s));
    }
    if let Some(ref mode) = request.amsi_etw {
        config_map.insert("Amsi/Etw Patch".to_owned(), serde_json::json!(mode));
    }
    let build_request = red_cell_common::operator::BuildPayloadRequestInfo {
        agent_type: agent_type.to_owned(),
        listener: request.listener.clone(),
        arch: request.arch.clone(),
        format: havoc_format.to_owned(),
        config: serde_json::Value::Object(config_map).to_string(),
    };

    tokio::spawn(async move {
        // Mark running.
        if let Err(e) = db
            .payload_builds()
            .update_status(&build_job_id, "running", None, None, None, None, None, &now_rfc3339())
            .await
        {
            tracing::warn!(build_id = %build_job_id, error = %e, "failed to update payload build status to running");
        }

        match payload_builder
            .build_payload(&listener_config, &build_request, ecdh_pub_key, |_progress| {})
            .await
        {
            Ok(artifact) => {
                let size = i64::try_from(artifact.bytes.len()).unwrap_or(i64::MAX);
                if let Err(e) = db
                    .payload_builds()
                    .update_status(
                        &build_job_id,
                        "done",
                        Some(&artifact.file_name),
                        Some(&artifact.bytes),
                        Some(size),
                        None,
                        artifact.export_name.as_deref(),
                        &now_rfc3339(),
                    )
                    .await
                {
                    tracing::warn!(build_id = %build_job_id, error = %e, "failed to update payload build status to done");
                }

                record_audit_entry(
                    &db,
                    &webhooks,
                    &actor,
                    "payload.build",
                    "payload",
                    Some(build_job_id),
                    audit_details(
                        AuditResultStatus::Success,
                        None,
                        None,
                        Some(parameter_object([
                            ("listener", Value::String(listener_name)),
                            ("arch", Value::String(arch)),
                            ("format", Value::String(format_cli)),
                        ])),
                    ),
                )
                .await;
            }
            Err(err) => {
                if let Err(e) = db
                    .payload_builds()
                    .update_status(
                        &build_job_id,
                        "error",
                        None,
                        None,
                        None,
                        Some(&err.to_string()),
                        None,
                        &now_rfc3339(),
                    )
                    .await
                {
                    tracing::warn!(build_id = %build_job_id, error = %e, "failed to update payload build status to error");
                }

                record_audit_entry(
                    &db,
                    &webhooks,
                    &actor,
                    "payload.build",
                    "payload",
                    Some(build_job_id),
                    audit_details(
                        AuditResultStatus::Failure,
                        None,
                        None,
                        Some(parameter_object([
                            ("listener", Value::String(listener_name)),
                            ("arch", Value::String(arch)),
                            ("format", Value::String(format_cli)),
                            ("error", Value::String(err.to_string())),
                        ])),
                    ),
                )
                .await;
            }
        }
    });

    (StatusCode::ACCEPTED, Json(PayloadBuildSubmitResponse { job_id })).into_response()
}

#[utoipa::path(
    get,
    path = "/payloads/jobs/{job_id}",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    params(
        ("job_id" = String, Path, description = "Build job identifier")
    ),
    responses(
        (status = 200, description = "Build job status", body = PayloadJobStatus),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 404, description = "Job not found", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
    )
)]
pub(super) async fn get_payload_job(
    State(state): State<TeamserverState>,
    Path(job_id): Path<String>,
    identity: ReadApiAccess,
) -> Response {
    match state.database.payload_builds().get_summary(&job_id).await {
        Ok(Some(record)) => {
            if let Err(err) =
                authorize_listener_access(&state.database, &identity.key_id, &record.listener).await
            {
                return authorization_error_to_response(err);
            }
            let payload_id = if record.status == "done" { Some(record.id.clone()) } else { None };
            Json(PayloadJobStatus {
                job_id: record.id,
                status: record.status,
                agent_type: record.agent_type,
                payload_id,
                size_bytes: record.size_bytes.map(|s| s as u64),
                error: record.error,
                export_name: record.export_name,
            })
            .into_response()
        }
        Ok(None) => json_error_response(
            StatusCode::NOT_FOUND,
            "job_not_found",
            format!("build job '{job_id}' not found"),
        ),
        Err(err) => {
            tracing::error!(error = %err, "failed to get payload build job");
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payload_job_fetch_failed",
                err.to_string(),
            )
        }
    }
}

// ── 导入 Linux 构建机产物 ────────────────────────────────────────────────────

#[utoipa::path(
    post,
    path = "/payloads/import",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    request_body = PayloadImportRequest,
    responses(
        (status = 201, description = "Phantom payload imported", body = PayloadImportResponse),
        (status = 400, description = "Invalid artifact encoding, format or name", body = ApiErrorBody),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = ApiErrorBody),
        (status = 404, description = "Listener not found", body = ApiErrorBody),
        (status = 413, description = "Artifact exceeds the import size limit", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
        (status = 500, description = "Internal server error while storing the artifact", body = ApiErrorBody),
    )
)]
pub(super) async fn import_payload(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Json(request): Json<PayloadImportRequest>,
) -> Response {
    // 先校验监听器访问权：无权操作该监听器的操作员不应通过错误差异探测其是否存在。
    if let Err(err) =
        authorize_listener_access(&state.database, &identity.key_id, &request.listener).await
    {
        return authorization_error_to_response(err);
    }

    // 导入记录必须绑定真实监听器：列表按监听器权限过滤，下载时还会再次授权；
    // 绑定一个不存在的名字会导致记录创建后永远看不到、也无法下载。
    if let Err(err) = state.listeners.summary(&request.listener).await {
        return match err {
            ListenerManagerError::ListenerNotFound { .. } => json_error_response(
                StatusCode::NOT_FOUND,
                "listener_not_found",
                format!("listener '{}' not found", request.listener),
            ),
            other => {
                tracing::error!(
                    listener = %request.listener,
                    error = %other,
                    "listener lookup failed during payload import"
                );
                json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "payload_import_listener_lookup_failed",
                    format!("failed to look up listener '{}': {other}", request.listener),
                )
            }
        };
    }

    let encoded = request.artifact_base64.trim();
    if encoded.is_empty() {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "empty_artifact",
            "artifact_base64 must not be empty".to_owned(),
        );
    }

    let artifact = match BASE64.decode(encoded) {
        Ok(bytes) => bytes,
        Err(err) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_artifact_encoding",
                format!("artifact_base64 is not valid base64: {err}"),
            );
        }
    };

    if artifact.is_empty() {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "empty_artifact",
            "decoded artifact is empty".to_owned(),
        );
    }
    if artifact.len() > PAYLOAD_IMPORT_MAX_BYTES {
        return json_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "artifact_too_large",
            format!(
                "artifact is {} bytes; the import limit is {} bytes",
                artifact.len(),
                PAYLOAD_IMPORT_MAX_BYTES
            ),
        );
    }
    if !artifact.starts_with(&ELF_MAGIC) {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_artifact_format",
            "artifact is not an ELF file (missing 0x7F ELF magic)".to_owned(),
        );
    }
    if artifact.len() < ELF_HEADER_MIN_LEN {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_artifact_format",
            "artifact is too short to contain an ELF64 header".to_owned(),
        );
    }
    let machine =
        u16::from_le_bytes([artifact[ELF_E_MACHINE_OFFSET], artifact[ELF_E_MACHINE_OFFSET + 1]]);
    if machine != ELF_MACHINE_X86_64 {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_artifact_arch",
            format!(
                "artifact ELF machine is 0x{machine:04X}; Phantom requires x86-64 (0x{ELF_MACHINE_X86_64:04X})"
            ),
        );
    }

    // 文件名参与界面 Agent 识别与下载头，必须服务端自行规范化，不能直接信任输入。
    // 同时只取路径最后一段，允许调用方直接传本机构建产物的完整路径。
    let name = match request.name.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        Some(raw) => super::loot::sanitize_filename(raw.rsplit(['/', '\\']).next().unwrap_or(raw)),
        None => PHANTOM_IMPORT_DEFAULT_NAME.to_owned(),
    };
    if !name.to_ascii_lowercase().starts_with("phantom") {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_payload_name",
            "payload name must start with 'phantom' so the UI can identify the agent".to_owned(),
        );
    }

    let payload_id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let size_bytes = u64::try_from(artifact.len()).unwrap_or(u64::MAX);
    let size_i64 = i64::try_from(size_bytes).unwrap_or(i64::MAX);

    let record = PayloadBuildRecord {
        id: payload_id.clone(),
        status: "done".to_owned(),
        name: name.clone(),
        arch: PHANTOM_IMPORT_ARCH.to_owned(),
        format: PHANTOM_IMPORT_FORMAT.to_owned(),
        listener: request.listener.clone(),
        agent_type: PHANTOM_IMPORT_AGENT.to_owned(),
        sleep_secs: None,
        artifact: Some(artifact),
        size_bytes: Some(size_i64),
        error: None,
        export_name: None,
        created_at: now.clone(),
        updated_at: now,
    };

    if let Err(err) = state.database.payload_builds().create(&record).await {
        tracing::error!(payload_id = %payload_id, error = %err, "failed to store imported payload");
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "payload_import_failed",
            err.to_string(),
        );
    }

    // 审计只记元数据，绝不记录产物内容：ELF 内含回调地址与初始化密钥。
    record_audit_entry(
        &state.database,
        &state.webhooks,
        &identity.key_id,
        "payload.import",
        "payload",
        Some(payload_id.clone()),
        audit_details(
            AuditResultStatus::Success,
            None,
            Some("import"),
            Some(parameter_object([
                ("listener", Value::String(request.listener.clone())),
                ("name", Value::String(name.clone())),
                ("arch", Value::String(PHANTOM_IMPORT_ARCH.to_owned())),
                ("format", Value::String(PHANTOM_IMPORT_FORMAT.to_owned())),
                ("agent", Value::String(PHANTOM_IMPORT_AGENT.to_owned())),
                ("size_bytes", Value::from(size_bytes)),
            ])),
        ),
    )
    .await;

    tracing::info!(
        payload_id = %payload_id,
        listener = %request.listener,
        size_bytes,
        "imported Phantom payload from external build host"
    );

    (StatusCode::CREATED, Json(PayloadImportResponse { payload_id, name, size_bytes }))
        .into_response()
}

#[utoipa::path(
    get,
    path = "/payloads/{id}/download",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    params(
        ("id" = String, Path, description = "Payload build identifier")
    ),
    responses(
        (status = 200, description = "Raw payload binary", content_type = "application/octet-stream"),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = ApiErrorBody),
        (status = 404, description = "Payload not found or not yet built", body = ApiErrorBody),
        (status = 410, description = "Payload is stale — listener config changed after this payload was built", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
    )
)]
pub(super) async fn download_payload(
    State(state): State<TeamserverState>,
    Path(id): Path<String>,
    identity: TaskAgentApiAccess,
) -> Response {
    match state.database.payload_builds().get(&id).await {
        Ok(Some(mut record)) if record.status == "done" && record.artifact.is_some() => {
            if let Err(err) =
                authorize_listener_access(&state.database, &identity.key_id, &record.listener).await
            {
                return authorization_error_to_response(err);
            }
            // SAFETY: guard above checks is_some(); use take() to avoid expect()/unwrap()
            let Some(artifact) = record.artifact.take() else {
                return json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "artifact unexpectedly missing".to_string(),
                );
            };
            // 文件名来源是 payload 构建记录，可能由外部输入经多跳写入，因此必须
            // 过一遍与 loot 下载同一套白名单清洗（含 CR/LF、引号、反斜杠、
            // 长度与目录穿越字符），再拼进 Content-Disposition 头。
            let file_name = if record.name.is_empty() {
                format!("payload-{id}.bin")
            } else {
                record.name.clone()
            };
            let file_name = super::loot::sanitize_filename(&file_name);
            let content_disposition = format!("attachment; filename=\"{file_name}\"");
            (
                StatusCode::OK,
                [
                    (CONTENT_TYPE, "application/octet-stream"),
                    (CONTENT_DISPOSITION, &content_disposition),
                ],
                artifact,
            )
                .into_response()
        }
        Ok(Some(record)) if record.status == "stale" => json_error_response(
            StatusCode::GONE,
            "payload_stale",
            format!(
                "payload '{id}' is stale — the listener config was updated after this \
                 payload was built; submit a new build request"
            ),
        ),
        Ok(Some(_)) => json_error_response(
            StatusCode::NOT_FOUND,
            "payload_not_ready",
            format!("payload '{id}' is not yet built or build failed"),
        ),
        Ok(None) => json_error_response(
            StatusCode::NOT_FOUND,
            "payload_not_found",
            format!("payload '{id}' not found"),
        ),
        Err(err) => {
            tracing::error!(error = %err, "failed to fetch payload for download");
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payload_download_failed",
                err.to_string(),
            )
        }
    }
}

#[utoipa::path(
    delete,
    path = "/payloads/{id}",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    params(("id" = String, Path, description = "Payload build identifier")),
    responses(
        (status = 204, description = "Payload build record and artifact deleted"),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = ApiErrorBody),
        (status = 404, description = "Payload not found", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
        (status = 500, description = "Internal server error during deletion", body = ApiErrorBody),
    )
)]
pub(super) async fn delete_payload(
    State(state): State<TeamserverState>,
    Path(id): Path<String>,
    identity: TaskAgentApiAccess,
) -> Response {
    // 先取摘要拿到监听器归属，确认当前操作员有权操作该监听器；
    // 产物可能包含回调地址和密钥，不能仅凭载荷 ID 就允许删除。
    let summary = match state.database.payload_builds().get_summary(&id).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return json_error_response(
                StatusCode::NOT_FOUND,
                "payload_not_found",
                format!("payload '{id}' not found"),
            );
        }
        Err(err) => {
            tracing::error!(%id, error = %err, "failed to fetch payload before deletion");
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payload_delete_failed",
                err.to_string(),
            );
        }
    };

    if let Err(err) =
        authorize_listener_access(&state.database, &identity.key_id, &summary.listener).await
    {
        return authorization_error_to_response(err);
    }

    match state.database.payload_builds().delete(&id).await {
        Ok(true) => {
            record_audit_entry(
                &state.database,
                &state.webhooks,
                &identity.key_id,
                "payload.delete",
                "payload",
                Some(id.clone()),
                audit_details(
                    AuditResultStatus::Success,
                    None,
                    Some("delete"),
                    Some(parameter_object([
                        ("listener", Value::String(summary.listener)),
                        ("payload", Value::String(summary.name)),
                    ])),
                ),
            )
            .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => {
            // get_summary 与 delete 之间存在并发删除窗口；按幂等语义返回 404。
            json_error_response(
                StatusCode::NOT_FOUND,
                "payload_not_found",
                format!("payload '{id}' not found"),
            )
        }
        Err(err) => {
            record_audit_entry(
                &state.database,
                &state.webhooks,
                &identity.key_id,
                "payload.delete",
                "payload",
                Some(id.clone()),
                audit_details(
                    AuditResultStatus::Failure,
                    None,
                    Some("delete"),
                    Some(parameter_object([
                        ("listener", Value::String(summary.listener)),
                        ("error", Value::String(err.to_string())),
                    ])),
                ),
            )
            .await;
            tracing::error!(%id, error = %err, "failed to delete payload build record");
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payload_delete_failed",
                err.to_string(),
            )
        }
    }
}

// ── Phantom 外部构建脚本 ─────────────────────────────────────────────────────

/// `GET /payloads/build-script` 的查询参数。
#[derive(Debug, Deserialize)]
pub(super) struct PayloadBuildScriptQuery {
    /// 目标监听器名；脚本会把该监听器的回连参数固化到 Phantom 产物里。
    listener: String,
}

/// 导出 Phantom 的 Linux 构建脚本。
///
/// 方案 B：teamserver 只部署在本机，Linux 机器只负责编译。脚本把当前
/// 监听器的回连地址、ECDH 公钥和初始化密钥写成 `export`，构建机执行后
/// cargo 会在编译期把它们固化进二进制。脚本体含密钥，因此：
/// - 仅对可执行任务的操作员开放，并再次校验监听器授权；
/// - 审计只记录环境变量键名，绝不记录值；
/// - 响应强制作为附件下载，避免浏览器直接内联展示。
#[utoipa::path(
    get,
    path = "/payloads/build-script",
    context_path = "/api/v1",
    tag = "payloads",
    security(("api_key" = [])),
    params(
        ("listener" = String, Query, description = "Listener name whose callback settings will be baked into Phantom")
    ),
    responses(
        (status = 200, description = "Shell script that builds Phantom with the listener settings", content_type = "text/x-shellscript"),
        (status = 400, description = "Listener protocol cannot be used by Phantom", body = ApiErrorBody),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = ApiErrorBody),
        (status = 404, description = "Listener not found", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
        (status = 500, description = "Internal server error while preparing the script", body = ApiErrorBody),
    )
)]
pub(super) async fn get_phantom_build_script(
    State(state): State<TeamserverState>,
    identity: TaskAgentApiAccess,
    Query(params): Query<PayloadBuildScriptQuery>,
) -> Response {
    // 与构建、导入接口保持同一授权顺序：先确认监听器可被当前操作员使用，
    // 避免通过 404/403 差异探测其他分组的监听器是否存在。
    if let Err(err) =
        authorize_listener_access(&state.database, &identity.key_id, &params.listener).await
    {
        return authorization_error_to_response(err);
    }

    let summary = match state.listeners.summary(&params.listener).await {
        Ok(summary) => summary,
        Err(ListenerManagerError::ListenerNotFound { .. }) => {
            return json_error_response(
                StatusCode::NOT_FOUND,
                "listener_not_found",
                format!("listener '{}' not found", params.listener),
            );
        }
        Err(err) => {
            tracing::error!(listener = %params.listener, error = %err, "listener lookup failed while exporting build script");
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "build_script_listener_lookup_failed",
                format!("failed to look up listener '{}': {err}", params.listener),
            );
        }
    };

    // 与正常构建共用同一 ECDH 取键逻辑：非 legacy HTTP 监听器才注入公钥，
    // 数据库错误必须显式失败，不能悄悄产出没有 ECDH 的脚本。
    let ecdh_pub_key = match ecdh_pub_key_for_archon_build(
        "Phantom",
        &summary.config,
        &params.listener,
        &state.database,
    )
    .await
    {
        Ok(key) => key,
        Err(message) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "ecdh_keypair_load_failed",
                message,
            );
        }
    };

    let env_vars = match crate::payload_builder::rust_agent::rust_agent_build_env(
        &summary.config,
        "PHANTOM",
        &state.profile.demon,
        ecdh_pub_key,
    )
    .await
    {
        Ok(vars) => vars,
        Err(crate::payload_builder::PayloadBuildError::InvalidRequest { message }) => {
            // SMB / DNS / 外部监听器不提供 Phantom 所需的 HTTP 回调地址，
            // 这是请求本身不适用，不是服务端故障。
            return json_error_response(StatusCode::BAD_REQUEST, "unsupported_listener", message);
        }
        Err(err) => {
            tracing::error!(listener = %params.listener, error = %err, "failed to prepare Phantom build environment");
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "build_script_failed",
                err.to_string(),
            );
        }
    };

    let script = crate::payload_builder::rust_agent::render_phantom_build_script(
        &params.listener,
        &env_vars,
        ecdh_pub_key.is_some(),
    );
    let filename = crate::payload_builder::rust_agent::build_script_filename(&params.listener);

    // 审计只收集键名：值里可能含初始化密钥和证书 PEM，不能落库。
    let env_keys = env_vars.iter().map(|(key, _)| Value::String(key.clone())).collect::<Vec<_>>();
    record_audit_entry(
        &state.database,
        &state.webhooks,
        &identity.key_id,
        "payload.build_script",
        "payload",
        None,
        audit_details(
            AuditResultStatus::Success,
            None,
            Some("export"),
            Some(parameter_object([
                ("listener", Value::String(params.listener.clone())),
                ("env_keys", Value::Array(env_keys)),
            ])),
        ),
    )
    .await;

    tracing::info!(
        listener = %params.listener,
        ecdh = ecdh_pub_key.is_some(),
        env_count = env_vars.len(),
        "exported Phantom build script"
    );

    let content_disposition = format!("attachment; filename=\"{filename}\"");
    (
        StatusCode::OK,
        [
            (CONTENT_TYPE, "text/x-shellscript; charset=utf-8"),
            (CONTENT_DISPOSITION, content_disposition.as_str()),
        ],
        script,
    )
        .into_response()
}

#[utoipa::path(
    post,
    path = "/payload-cache",
    context_path = "/api/v1",
    tag = "payload_cache",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "Cache flushed", body = FlushPayloadCacheResponse),
        (status = 401, description = "Missing or invalid API key", body = ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = ApiErrorBody),
        (status = 500, description = "Failed to flush cache", body = ApiErrorBody)
    )
)]
pub(super) async fn flush_payload_cache(
    State(state): State<TeamserverState>,
    _identity: AdminApiAccess,
) -> Response {
    match state.payload_builder.cache().flush().await {
        Ok(flushed) => {
            tracing::info!(flushed, "payload cache flushed via REST endpoint");
            Json(FlushPayloadCacheResponse { flushed }).into_response()
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to flush payload cache");
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cache_flush_failed",
                err.to_string(),
            )
        }
    }
}
