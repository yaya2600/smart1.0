//! Versioned REST API framework for the Red Cell teamserver.
//!
//! Sub-modules by concern:
//! - [`auth`] — fixed local identity and guards for handler signatures
//! - [`errors`] — Standard error envelope types and helpers
//! - [`health`] — Health-check endpoint and response types
//! - [`docs`] — OpenAPI / Swagger documentation setup
//! - [`session`] — Session WebSocket dispatch (NDJSON → REST bridge)
//! - [`screen`] — 屏幕帧快照拉取端（meta / frame / keyframe）

pub mod agents;
pub mod ai;
pub mod auth;
mod debug;
mod docs;
pub mod errors;
mod health;
pub mod listeners;
pub mod loot;
pub mod payload;
mod profile;
mod screen;
mod server_logs;
pub(crate) mod session;
pub mod transfers;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post, put};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::MAX_AGENT_MESSAGE_LEN;
use crate::app::TeamserverState;

// Re-export public types that were previously defined in this module,
// preserving the `crate::api::X` and `super::X` import paths.
pub use auth::{
    AdminApiAccess, ApiIdentity, ApiPermissionGuard, ApiRuntime, AuthMethod,
    ListenerManagementApiAccess, ReadApiAccess, TaskAgentApiAccess,
};
pub use errors::{ApiErrorBody, ApiErrorDetail, json_error_response};
pub(crate) use session::session_api_dispatch_line;

const API_VERSION: &str = "v1";
const API_PREFIX: &str = "/api/v1";
const OPENAPI_PATH: &str = "/api/v1/openapi.json";
const DOCS_PATH: &str = "/api/v1/docs";
const OPENAPI_ROUTE: &str = "/openapi.json";
const DOCS_ROUTE: &str = "/docs";

// ── Route assembly ──────────────────────────────────────────────────────────

/// Build the `/api/v1` router, including version metadata and OpenAPI docs.
pub fn api_routes(_api: ApiRuntime) -> Router<TeamserverState> {
    let protected = Router::new()
        .route("/agents", get(agents::list_agents))
        .route("/agents/{id}", get(agents::get_agent).delete(agents::kill_agent))
        .route("/agents/{id}/task", post(agents::queue_agent_task))
        .route("/agents/{id}/output", get(agents::get_agent_output))
        .route("/agents/{id}/task-status", get(agents::task_status::get_agent_task_status))
        .route("/agents/{id}/debug/packet-ring", get(agents::get_agent_packet_ring))
        .route("/agents/{id}/upload", post(agents::transfer::agent_upload))
        .route("/agents/{id}/download", post(agents::transfer::agent_download))
        .route("/agents/{id}/upload/init", post(agents::upload_session::upload_init))
        .route("/agents/{id}/upload/{upload_id}/chunk", post(agents::upload_session::upload_chunk))
        .route(
            "/agents/{id}/upload/{upload_id}/commit",
            post(agents::upload_session::upload_commit),
        )
        .route("/agents/{id}/upload/{upload_id}/status", get(agents::upload_session::upload_status))
        .route("/agents/{id}/upload/{upload_id}", delete(agents::upload_session::upload_cancel))
        .route("/ai/status", get(ai::get_status))
        .route("/ai/skills", get(ai::get_skills))
        .route("/ai/runs", post(ai::start_run))
        .route("/ai/runs/{run_id}", get(ai::get_run))
        .route("/ai/runs/{run_id}/events", get(ai::run_events))
        .route("/ai/runs/{run_id}/confirm", post(ai::confirm_run))
        .route("/ai/runs/{run_id}/cancel", post(ai::cancel_run))
        .route("/ai/runs/{run_id}/deny", post(ai::deny_run))
        .route("/ai/pending", get(ai::list_pending))
        .route("/ai/runs/{run_id}/resume", post(ai::resume_run))
        .route("/ai/runs/{run_id}/tool-calls", get(ai::list_tool_calls))
        .route("/ai/runs/{run_id}/tool-calls/{call_id}", post(ai::resolve_tool_call))
        .route("/ai/knowledge", get(ai::list_knowledge).post(ai::insert_knowledge))
        .route("/ai/knowledge/{id}", delete(ai::delete_knowledge))
        .route("/ai/memory", get(ai::list_memory).post(ai::insert_memory))
        .route("/ai/memory/export", get(ai::export_memory))
        .route("/ai/memory/history", get(ai::memory_history))
        .route("/ai/memory/{id}", delete(ai::delete_memory))
        .route("/ai/sessions/{session_id}/distill", post(ai::distill_session))
        .route("/credentials", get(loot::list_credentials).post(loot::create_credential))
        .route("/credentials/{id}", get(loot::get_credential))
        .route("/jobs", get(loot::list_jobs))
        .route("/jobs/{agent_id}/{request_id}", get(loot::get_job))
        .route("/loot", get(loot::list_loot))
        .route("/loot/{id}", get(loot::get_loot))
        .route("/transfers", get(transfers::list_transfers).delete(transfers::clear_transfers))
        .route("/transfers/{id}", delete(transfers::delete_transfer))
        .route("/listeners", get(listeners::list_listeners).post(listeners::create_listener))
        .route(
            "/listeners/{name}",
            get(listeners::get_listener)
                .put(listeners::update_listener)
                .delete(listeners::delete_listener),
        )
        .route("/listeners/{name}/start", put(listeners::start_listener))
        .route("/listeners/{name}/stop", put(listeners::stop_listener))
        .route("/listeners/{name}/mark", post(listeners::mark_listener))
        .route("/listeners/{name}/tls-cert", post(listeners::reload_listener_tls_cert))
        .route("/payloads", get(payload::list_payloads))
        .route("/payloads/capabilities", get(payload::get_payload_capabilities))
        .route("/payloads/build", post(payload::submit_payload_build))
        .route("/payloads/import", post(payload::import_payload))
        .route("/payloads/build-script", get(payload::get_phantom_build_script))
        .route("/payloads/jobs/{job_id}", get(payload::get_payload_job))
        .route("/payloads/{id}", delete(payload::delete_payload))
        .route("/payloads/{id}/download", get(payload::download_payload))
        .route("/payload-cache", post(payload::flush_payload_cache))
        .route("/ws", get(crate::session_ws::session_ws_handler))
        .route("/debug/server-logs", get(server_logs::get_server_logs))
        .route("/debug/corpus-keys", get(debug::get_corpus_keys))
        .route("/health", get(health::get_health))
        .route("/profile", get(profile::get_profile))
        .route("/screen/{id}/meta", get(screen::get_screen_meta))
        .route("/screen/{id}/frame", get(screen::get_screen_frame))
        .route("/screen/{id}/keyframe", post(screen::request_screen_keyframe))
        .route("/metrics", get(crate::metrics::get_metrics))
        .layer(DefaultBodyLimit::max(MAX_AGENT_MESSAGE_LEN));

    // 路由不再做鉴权；`_api` 保留参数是为了让调用点与测试夹具零改动。
    Router::new()
        .route("/", get(docs::api_root))
        .merge(protected)
        .merge(SwaggerUi::new(DOCS_ROUTE).url(OPENAPI_ROUTE, docs::ApiDoc::openapi()))
        .fallback(errors::api_not_found)
}

// ── Shared helpers used by sub-modules ──────────────────────────────────────

/// Parse a hex-encoded agent id from a REST path segment.
pub(super) fn parse_api_agent_id(value: &str) -> Result<u32, crate::websocket::AgentCommandError> {
    use crate::websocket::AgentCommandError;

    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AgentCommandError::MissingAgentId);
    }

    let hex_digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);

    u32::from_str_radix(hex_digits, 16)
        .map_err(|_| AgentCommandError::InvalidAgentId { agent_id: trimmed.to_owned() })
}

/// Generate a short random task ID.
pub(super) fn next_task_id() -> String {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    format!("{:08X}", u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Format the current UTC time as RFC 3339.
pub(super) fn now_rfc3339() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(test)]
mod tests;
