//! Shared helpers for listener lifecycle integration tests.
//!
//! Import this module in each listener-lifecycle test file with
//! `mod listener_helpers;`. These helpers build minimal HTTP listener configs
//! for the [`ListenerManager`] lifecycle tests.

// Not every test file uses every helper; suppress dead_code warnings for this module.
#![allow(dead_code)]

use red_cell::{AgentRegistry, Database, EventBus, ListenerManager, SocketRelayManager};
use red_cell_common::{HttpListenerConfig, ListenerConfig};

/// Create a minimal in-memory [`ListenerManager`] for testing.
pub async fn test_manager() -> Result<ListenerManager, Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    Ok(ListenerManager::new(database, registry, events, sockets))
}

/// Build a minimal HTTP listener config bound to `port`.
pub fn http_config(name: &str, port: u16) -> ListenerConfig {
    http_config_with_time(name, port, None, None)
}

/// Build an HTTP listener config with optional `kill_date` and `working_hours`.
pub fn http_config_with_time(
    name: &str,
    port: u16,
    kill_date: Option<&str>,
    working_hours: Option<&str>,
) -> ListenerConfig {
    ListenerConfig::from(HttpListenerConfig {
        name: name.to_owned(),
        kill_date: kill_date.map(str::to_owned),
        working_hours: working_hours.map(str::to_owned),
        hosts: vec!["127.0.0.1".to_owned()],
        host_bind: "127.0.0.1".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: port,
        port_conn: Some(port),
        method: Some("POST".to_owned()),
        behind_redirector: false,
        trusted_proxy_peers: Vec::new(),
        user_agent: None,
        headers: Vec::new(),
        uris: vec!["/".to_owned()],
        host_header: None,
        secure: false,
        cert: None,
        response: None,
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        legacy_mode: true,
        suppress_opsec_warnings: true,
    })
}
