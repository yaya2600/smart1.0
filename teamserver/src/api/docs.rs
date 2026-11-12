//! OpenAPI / Swagger documentation setup and API root endpoint.

use axum::Json;
use red_cell_common::ListenerConfig;
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};
use super::{API_PREFIX, API_VERSION, DOCS_PATH, OPENAPI_PATH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct ApiInfoResponse {
    /// API 版本号。
    version: String,
    /// 路由前缀。
    prefix: String,
    /// OpenAPI 描述文件路径。
    openapi_path: String,
    /// Swagger UI 路径。
    documentation_path: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        api_root,
        super::health::get_health,
        super::agents::read::list_agents,
        super::agents::read::get_agent,
        super::agents::tasking::kill_agent,
        super::agents::tasking::queue_agent_task,
        super::agents::read::get_agent_output,
        super::agents::task_status::get_agent_task_status,
        super::agents::transfer::agent_upload,
        super::agents::transfer::agent_download,
        super::agents::upload_session::upload_init,
        super::agents::upload_session::upload_chunk,
        super::agents::upload_session::upload_commit,
        super::agents::upload_session::upload_status,
        super::agents::upload_session::upload_cancel,
        super::loot::list_credentials,
        super::loot::create_credential,
        super::loot::get_credential,
        super::loot::list_jobs,
        super::loot::get_job,
        super::loot::list_loot,
        super::loot::get_loot,
        super::transfers::list_transfers,
        super::transfers::clear_transfers,
        super::transfers::delete_transfer,
        super::listeners::list_listeners,
        super::listeners::create_listener,
        super::listeners::get_listener,
        super::listeners::update_listener,
        super::listeners::delete_listener,
        super::listeners::start_listener,
        super::listeners::stop_listener,
        super::listeners::mark_listener,
        super::listeners::reload_listener_tls_cert,
        super::payload::list_payloads,
        super::payload::submit_payload_build,
        super::payload::import_payload,
        super::payload::get_phantom_build_script,
        super::payload::get_payload_job,
        super::payload::download_payload,
        super::payload::flush_payload_cache,
        super::agents::debug::get_agent_packet_ring,
        super::screen::get_screen_meta,
        super::screen::get_screen_frame,
        super::screen::request_screen_keyframe
    ),
    components(
        schemas(
            super::errors::ApiErrorBody,
            super::errors::ApiErrorDetail,
            ApiInfoResponse,
            super::health::HealthResponse,
            super::health::HealthAgentCounts,
            super::health::HealthListenerCounts,
            super::health::HealthFailedSubsystem,
            super::health::HealthSubsystemError,
            super::payload::FlushPayloadCacheResponse,
            super::payload::PayloadSummary,
            super::payload::PayloadBuildRequest,
            super::payload::PayloadBuildSubmitResponse,
            super::payload::PayloadImportRequest,
            super::payload::PayloadImportResponse,
            super::payload::PayloadJobStatus,
            super::agents::AgentTaskQueuedResponse,
            super::agents::read::AgentOutputEntry,
            super::agents::read::AgentOutputPage,
            super::agents::task_status::AgentTaskLifecycle,
            super::agents::task_status::AgentTaskStatusBody,
            super::agents::task_status::AgentTaskQueuedSnapshot,
            super::agents::task_status::AgentTaskDispatchSnapshot,
            super::agents::task_status::AgentTaskResponseSnapshot,
            super::agents::AgentUploadRequest,
            super::agents::AgentDownloadRequest,
            super::agents::upload_session::UploadInitRequest,
            super::agents::upload_session::UploadInitResponse,
            super::agents::upload_session::UploadChunkRequest,
            super::agents::upload_session::UploadChunkResponse,
            super::agents::upload_session::UploadCommitResponse,
            super::agents::upload_session::UploadStatusResponse,
            super::agents::read::ApiAgentInfo,
            super::loot::CredentialPage,
            super::loot::CredentialSummary,
            super::loot::JobPage,
            super::loot::JobSummary,
            super::loot::LootPage,
            super::transfers::TransferSummary,
            super::transfers::TransferPage,
            super::loot::LootSummary,
            red_cell_common::operator::AgentTaskInfo,
            ListenerConfig,
            crate::listeners::ListenerSummary,
            crate::listeners::ListenerMarkRequest,
            crate::PersistedListenerState,
            crate::ListenerStatus,
            red_cell_common::ListenerProtocol,
            red_cell_common::HttpListenerConfig,
            red_cell_common::ListenerTlsConfig,
            red_cell_common::HttpListenerResponseConfig,
            red_cell_common::HttpListenerProxyConfig,
            super::listeners::TlsCertReloadRequest,
            super::agents::debug::PacketRingFrame,
            super::agents::debug::PacketRingResponse,
            super::screen::ScreenMetaResponse,
            super::screen::ScreenStatsBody,
            super::screen::KeyframeRequestBody,
            super::screen::KeyframeRequestResponse
        )
    ),
    tags(
        (name = "rest", description = "Versioned REST API for Red Cell automation clients"),
        (name = "credentials", description = "Captured credential inventory endpoints"),
        (name = "agents", description = "Agent inventory and tasking endpoints"),
        (name = "jobs", description = "Queued agent job inspection endpoints"),
        (name = "loot", description = "Captured loot listing and download endpoints"),
        (name = "listeners", description = "Listener lifecycle management endpoints"),
        (name = "payloads", description = "Payload build and download endpoints"),
        (name = "payload_cache", description = "Payload build artifact cache management"),
        (name = "screen", description = "屏幕帧快照拉取端点（单机拉取式，无推流）")
    )
)]
pub(super) struct ApiDoc;

#[utoipa::path(
    get,
    path = "/",
    context_path = "/api/v1",
    tag = "rest",
    responses(
        (status = 200, description = "API version and discovery metadata", body = ApiInfoResponse)
    )
)]
pub(super) async fn api_root() -> Json<ApiInfoResponse> {
    Json(ApiInfoResponse {
        version: API_VERSION.to_owned(),
        prefix: API_PREFIX.to_owned(),
        openapi_path: OPENAPI_PATH.to_owned(),
        documentation_path: DOCS_PATH.to_owned(),
    })
}
