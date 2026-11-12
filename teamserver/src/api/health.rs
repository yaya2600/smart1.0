//! Health-check endpoint and response types.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use tracing::warn;
use utoipa::ToSchema;

use crate::app::TeamserverState;

use super::auth::ReadApiAccess;

/// Subsystem that failed while assembling the health snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum HealthFailedSubsystem {
    /// Listener inventory could not be read from the listener manager.
    Listeners,
}

/// One failed health probe — preserves the error for operators and monitors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct HealthSubsystemError {
    /// Which subsystem failed.
    subsystem: HealthFailedSubsystem,
    /// Display string of the underlying error.
    message: String,
}

/// Agent population counts returned by the health endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct HealthAgentCounts {
    /// Number of agents currently marked active.
    active: u64,
    /// Total number of agents tracked (active + dead).
    total: u64,
}

/// Listener population counts returned by the health endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct HealthListenerCounts {
    /// Number of listeners currently running.
    running: u64,
    /// Number of listeners that are stopped, created, or in error state.
    stopped: u64,
}

/// Full health check response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct HealthResponse {
    /// Overall health status — `"ok"` only when the database probe and all
    /// subsystem inventory probes succeed; `"degraded"` when the database is unhealthy
    /// or any entry appears in [`Self::subsystem_errors`].
    status: String,
    /// Seconds since the teamserver process started.
    uptime_secs: u64,
    /// Number of operators currently connected via WebSocket.
    active_operators: u64,
    /// Agent inventory counts.
    agents: HealthAgentCounts,
    /// Listener lifecycle counts.
    listeners: HealthListenerCounts,
    /// Database probe result — `"ok"` or `"degraded"`.
    database: String,
    /// Subsystem collection failures (empty when the listener inventory probe succeeds).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    subsystem_errors: Vec<HealthSubsystemError>,
    /// 屏幕流 UDP 端口（number）：绑定成功后为真实端口，端口配 0 时是系统分配值。
    screen_udp_port: u16,
    /// 屏幕流 UDP 对外公告主机（string）：空串表示 master 复用当前连接主机名。
    screen_udp_host: String,
}

#[utoipa::path(
    get,
    path = "/health",
    context_path = "/api/v1",
    tag = "rest",
    security(("api_key" = [])),
    responses(
        (status = 200, description = "Teamserver health snapshot", body = HealthResponse),
        (status = 401, description = "Missing or invalid API key", body = super::errors::ApiErrorBody),
        (status = 403, description = "API key role lacks permission", body = super::errors::ApiErrorBody),
        (status = 429, description = "Rate limit exceeded", body = super::errors::ApiErrorBody)
    )
)]
pub(super) async fn get_health(
    State(state): State<TeamserverState>,
    _identity: ReadApiAccess,
) -> Json<HealthResponse> {
    let uptime_secs = state.started_at.elapsed().as_secs();
    let active_operators = state.connections.authenticated_count().await as u64;

    let all_agents = state.agent_registry.list().await;
    let active = all_agents.iter().filter(|a| a.active).count() as u64;
    let total = all_agents.len() as u64;

    let mut subsystem_errors: Vec<HealthSubsystemError> = Vec::new();

    let (running, stopped) = match state.listeners.list().await {
        Ok(all_listeners) => {
            let running = all_listeners
                .iter()
                .filter(|l| l.state.status == crate::ListenerStatus::Running)
                .count() as u64;
            let stopped = all_listeners
                .iter()
                .filter(|l| l.state.status != crate::ListenerStatus::Running)
                .count() as u64;
            (running, stopped)
        }
        Err(error) => {
            warn!(%error, "health snapshot: failed to list listeners");
            subsystem_errors.push(HealthSubsystemError {
                subsystem: HealthFailedSubsystem::Listeners,
                message: error.to_string(),
            });
            (0, 0)
        }
    };

    let db_ok = state.database.probe(std::time::Duration::from_millis(500)).await;
    let db_status = if db_ok { "ok".to_owned() } else { "degraded".to_owned() };

    let overall = overall_health_status(&db_status, &subsystem_errors);
    // 屏幕流端点来自进程级公告；未启动 UDP 的模式下返回默认端口与空主机。
    let screen_udp = crate::screen_udp::screen_udp_endpoint();

    Json(HealthResponse {
        status: overall,
        uptime_secs,
        active_operators,
        agents: HealthAgentCounts { active, total },
        listeners: HealthListenerCounts { running, stopped },
        database: db_status,
        subsystem_errors,
        screen_udp_port: screen_udp.port,
        screen_udp_host: screen_udp.host,
    })
}

/// Fold database status and subsystem probe outcomes into the single `status` string.
fn overall_health_status(database: &str, subsystem_errors: &[HealthSubsystemError]) -> String {
    if database != "ok" || !subsystem_errors.is_empty() {
        "degraded".to_owned()
    } else {
        "ok".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_ok_only_when_db_ok_and_no_subsystem_errors() {
        assert_eq!(overall_health_status("ok", &[]), "ok",);
    }

    #[test]
    fn overall_degraded_when_database_degraded() {
        assert_eq!(overall_health_status("degraded", &[]), "degraded",);
    }

    #[test]
    fn health_response_omits_empty_subsystem_errors_in_json() {
        let body = HealthResponse {
            status: "ok".to_owned(),
            uptime_secs: 1,
            active_operators: 0,
            agents: HealthAgentCounts { active: 0, total: 0 },
            listeners: HealthListenerCounts { running: 0, stopped: 0 },
            database: "ok".to_owned(),
            subsystem_errors: vec![],
            screen_udp_port: crate::DEFAULT_SCREEN_UDP_PORT,
            screen_udp_host: String::new(),
        };
        let v = serde_json::to_value(&body).expect("serialize");
        assert!(v.get("subsystem_errors").is_none());
    }

    #[test]
    fn health_response_serializes_subsystem_errors_when_present() {
        let body = HealthResponse {
            status: "degraded".to_owned(),
            uptime_secs: 0,
            active_operators: 0,
            agents: HealthAgentCounts { active: 0, total: 0 },
            listeners: HealthListenerCounts { running: 0, stopped: 0 },
            database: "ok".to_owned(),
            subsystem_errors: vec![HealthSubsystemError {
                subsystem: HealthFailedSubsystem::Listeners,
                message: "listener inventory unavailable".to_owned(),
            }],
            screen_udp_port: crate::DEFAULT_SCREEN_UDP_PORT,
            screen_udp_host: String::new(),
        };
        let v = serde_json::to_value(&body).expect("serialize");
        let errs = v.get("subsystem_errors").expect("subsystem_errors present");
        assert_eq!(errs[0]["subsystem"], "listeners");
        assert_eq!(errs[0]["message"], "listener inventory unavailable");
    }
}
