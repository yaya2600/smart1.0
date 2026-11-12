//! Profile introspection endpoint.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;

use crate::app::TeamserverState;

use super::auth::AdminApiAccess;

/// Summary of a configured HTTP listener.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(super) struct ProfileHttpListenerEntry {
    name: String,
    protocol: String,
    host_bind: String,
    port_bind: u16,
    port_conn: Option<u16>,
    hosts: Vec<String>,
    secure: bool,
}

/// HTTP listener summaries (the only transport type).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(super) struct ProfileListeners {
    http: Vec<ProfileHttpListenerEntry>,
}

/// Demon default settings from the profile.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(super) struct ProfileDemonDefaults {
    sleep: Option<u64>,
    jitter: Option<u8>,
    indirect_syscall: bool,
    stack_duplication: bool,
    sleep_technique: Option<String>,
}

/// Effective teamserver profile (secrets redacted).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(super) struct ProfileResponse {
    path: String,
    host: String,
    port: u16,
    listeners: ProfileListeners,
    demon: ProfileDemonDefaults,
}

#[utoipa::path(
    get,
    path = "/profile",
    context_path = "/api/v1",
    tag = "rest",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "Effective profile (secrets redacted)", body = ProfileResponse),
        (status = 401, description = "Missing or invalid API key", body = super::errors::ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = super::errors::ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = super::errors::ApiErrorBody)
    )
)]
pub(super) async fn get_profile(
    State(state): State<TeamserverState>,
    _identity: AdminApiAccess,
) -> Json<ProfileResponse> {
    let profile = &state.profile;


    let http_listeners: Vec<ProfileHttpListenerEntry> = profile
        .listeners
        .http
        .iter()
        .map(|l| ProfileHttpListenerEntry {
            name: l.name.clone(),
            protocol: if l.secure { "https".to_owned() } else { "http".to_owned() },
            host_bind: l.host_bind.clone(),
            port_bind: l.port_bind,
            port_conn: l.port_conn,
            hosts: l.hosts.clone(),
            secure: l.secure,
        })
        .collect();

    Json(ProfileResponse {
        path: state.profile_path.clone(),
        host: profile.teamserver.host.clone(),
        port: profile.teamserver.port,
        listeners: ProfileListeners { http: http_listeners },
        demon: ProfileDemonDefaults {
            sleep: profile.demon.sleep,
            jitter: profile.demon.jitter,
            indirect_syscall: profile.demon.indirect_syscall,
            stack_duplication: profile.demon.stack_duplication,
            sleep_technique: profile.demon.sleep_technique.clone(),
        },
    })
}
