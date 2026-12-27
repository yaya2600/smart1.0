mod http_body_precheck;
mod http_proxy_headers;
mod http_request_matching;
mod http_tls;
mod lifecycle;
mod lifecycle_http;

use std::net::TcpListener as StdTcpListener;
use std::time::Duration;

use super::{ListenerManager, ListenerManagerError, ListenerStatus, ListenerSummary};
use red_cell_common::AgentEncryptionInfo;
use red_cell_common::crypto::{AGENT_IV_LENGTH, AGENT_KEY_LENGTH};
use red_cell_common::operator::ListenerInfo;
use red_cell_common::{HttpListenerConfig, ListenerConfig, ListenerProtocol};
use reqwest::Client;
use smartlink_core::AgentRegistry;
use smartlink_core::Database;
use smartlink_core::EventBus;
use smartlink_core::SocketRelayManager;
use smartlink_core::database::PersistedListenerState;
use tokio::time::sleep;
use zeroize::Zeroizing;

/// Generate a non-degenerate test key from a seed byte.
fn test_key(seed: u8) -> [u8; AGENT_KEY_LENGTH] {
    core::array::from_fn(|i| seed.wrapping_add(i as u8))
}

/// Generate a non-degenerate test IV from a seed byte.
fn test_iv(seed: u8) -> [u8; AGENT_IV_LENGTH] {
    core::array::from_fn(|i| seed.wrapping_add(i as u8))
}

/// Build a valid ECDH registration packet and return its derived session key.
fn ecdh_registration_body(
    keypair: &red_cell_common::crypto::ecdh::ListenerKeypair,
    agent_id: u32,
) -> (Vec<u8>, [u8; 32]) {
    let metadata = crate::listeners::http::test_helpers::build_ecdh_metadata(
        agent_id,
        "wkstn-01",
        "10.0.0.25",
        1337,
        1338,
        1,
        0b11,
    );
    red_cell_common::crypto::ecdh::build_registration_packet(&keypair.public_bytes, &metadata)
        .expect("build registration packet")
}

fn http_listener(name: &str, port: u16) -> ListenerConfig {
    ListenerConfig::from(HttpListenerConfig {
        name: name.to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["127.0.0.1".to_owned()],
        host_bind: "127.0.0.1".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: port,
        port_conn: Some(port),
        method: None,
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
        suppress_opsec_warnings: true,
    })
}

fn https_listener(name: &str, port: u16) -> ListenerConfig {
    ListenerConfig::from(HttpListenerConfig {
        name: name.to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["localhost".to_owned()],
        host_bind: "127.0.0.1".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: port,
        port_conn: Some(port),
        method: None,
        behind_redirector: false,
        trusted_proxy_peers: Vec::new(),
        user_agent: None,
        headers: Vec::new(),
        uris: vec!["/".to_owned()],
        host_header: None,
        secure: true,
        cert: None,
        response: None,
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        suppress_opsec_warnings: true,
    })
}
async fn manager() -> Result<ListenerManager, ListenerManagerError> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    Ok(ListenerManager::new(database, registry, events, sockets))
}

/// Return a port that is free on 127.0.0.1 and is unique across all concurrent callers
/// within this test binary.
///
/// Binds to port 0 so the OS kernel assigns an ephemeral port. This is safe
/// across nextest process boundaries because the kernel's ephemeral allocator
/// avoids handing out the same port to concurrent callers. The socket is
/// dropped after reading the assigned port — callers that start real
/// listeners should use [`create_and_start_http`] which retries on
/// `EADDRINUSE` to cover the brief TOCTOU window.
fn available_port() -> Result<u16, Box<dyn std::error::Error>> {
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// Create and start an HTTP listener, retrying with a fresh port when the
/// initial candidate was stolen between `available_port()` and the actual
/// `TcpListener::bind` inside the listener runtime (TOCTOU race).
async fn create_and_start_http(
    manager: &ListenerManager,
    name: &str,
) -> Result<u16, Box<dyn std::error::Error>> {
    const MAX_ATTEMPTS: usize = 5;
    for attempt in 0..MAX_ATTEMPTS {
        let port = available_port()?;
        manager.create(http_listener(name, port)).await?;
        match manager.start(name).await {
            Ok(_) => return Ok(port),
            Err(ListenerManagerError::StartFailed { ref message, .. })
                if message.contains("Address already in use")
                    || message.contains("os error 98") =>
            {
                // Port was stolen — delete the listener and retry.
                tracing::debug!(
                    %name,
                    %port,
                    %attempt,
                    "port conflict during start, retrying with a new port"
                );
                manager.delete(name).await?;
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(format!("failed to start listener `{name}` after {MAX_ATTEMPTS} port attempts").into())
}

/// Same as [`create_and_start_http`] but creates an HTTPS/TLS listener.
async fn create_and_start_https(
    manager: &ListenerManager,
    name: &str,
) -> Result<u16, Box<dyn std::error::Error>> {
    const MAX_ATTEMPTS: usize = 5;
    for attempt in 0..MAX_ATTEMPTS {
        let port = available_port()?;
        manager.create(https_listener(name, port)).await?;
        match manager.start(name).await {
            Ok(_) => return Ok(port),
            Err(ListenerManagerError::StartFailed { ref message, .. })
                if message.contains("Address already in use")
                    || message.contains("os error 98") =>
            {
                tracing::debug!(
                    %name,
                    %port,
                    %attempt,
                    "port conflict during start, retrying with a new port"
                );
                manager.delete(name).await?;
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(format!("failed to start HTTPS listener `{name}` after {MAX_ATTEMPTS} port attempts")
        .into())
}

async fn wait_for_listener_status(
    manager: &ListenerManager,
    name: &str,
    expected: ListenerStatus,
) -> Result<(), ListenerManagerError> {
    for _ in 0..40 {
        if manager.summary(name).await?.state.status == expected {
            return Ok(());
        }
        sleep(Duration::from_millis(25)).await;
    }

    Err(ListenerManagerError::InvalidConfig {
        message: format!("listener `{name}` did not reach expected status {expected:?}"),
    })
}

async fn wait_for_listener(port: u16, secure: bool) -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::builder().danger_accept_invalid_certs(true).build()?;
    let scheme = if secure { "https" } else { "http" };
    let url = format!("{scheme}://127.0.0.1:{port}/");

    for _ in 0..40 {
        match client.get(&url).send().await {
            Ok(_) => return Ok(()),
            Err(_) => sleep(Duration::from_millis(25)).await,
        }
    }

    Err(format!("listener on port {port} did not become ready").into())
}

fn sample_agent_info(
    agent_id: u32,
    key: [u8; AGENT_KEY_LENGTH],
    iv: [u8; AGENT_IV_LENGTH],
) -> red_cell_common::AgentRecord {
    red_cell_common::AgentRecord {
        agent_id,
        active: true,
        reason: String::new(),
        note: String::new(),
        encryption: AgentEncryptionInfo {
            aes_key: Zeroizing::new(key.to_vec()),
            aes_iv: Zeroizing::new(iv.to_vec()),
            monotonic_ctr: false,
        },
        hostname: "wkstn-01".to_owned(),
        username: "operator".to_owned(),
        domain_name: "REDCELL".to_owned(),
        external_ip: "203.0.113.10".to_owned(),
        internal_ip: "10.0.0.25".to_owned(),
        process_name: "explorer.exe".to_owned(),
        process_path: "C:\\Windows\\explorer.exe".to_owned(),
        base_address: 0x401000,
        process_pid: 1337,
        process_tid: 1338,
        process_ppid: 512,
        process_arch: "x64".to_owned(),
        elevated: true,
        os_version: "Windows 11".to_owned(),
        os_build: 0,
        os_arch: "x64".to_owned(),
        sleep_delay: 15,
        sleep_jitter: 20,
        kill_date: Some(1_893_456_000),
        working_hours: Some(0b101010),
        first_call_in: "2026-03-09T19:00:00Z".to_owned(),
        last_call_in: "2026-03-09T19:01:00Z".to_owned(),
        archon_magic: None,
    }
}

/// 构造 Demon INIT 命令的明文载荷（与头布局无关）。
/// 构造旧版 Demon 头布局的 INIT 请求体（0xDEADBEEF 指纹），
/// 仅供断言非 legacy 监听器必须返回 404 的用例使用。
// --- listener lifecycle event payload helpers ---

fn minimal_http_summary(name: &str) -> ListenerSummary {
    ListenerSummary {
        name: name.to_owned(),
        protocol: ListenerProtocol::Http,
        state: PersistedListenerState { status: ListenerStatus::Created, last_error: None },
        config: http_listener(name, 8080),
    }
}

fn valid_http_listener_info() -> ListenerInfo {
    ListenerInfo {
        name: Some("http-test".to_owned()),
        protocol: Some("Http".to_owned()),
        host_bind: Some("0.0.0.0".to_owned()),
        host_rotation: Some("round-robin".to_owned()),
        port_bind: Some("443".to_owned()),
        secure: Some("false".to_owned()),
        ..ListenerInfo::default()
    }
}
