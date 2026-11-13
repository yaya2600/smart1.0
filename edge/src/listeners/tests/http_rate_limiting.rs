use super::super::MAX_DEMON_INIT_ATTEMPTS_PER_IP;
use super::*;
use axum::http::StatusCode;

#[tokio::test]
async fn http_listener_unknown_reconnect_probes_share_per_ip_budget()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let manager = ListenerManager::new(database.clone(), registry, events, sockets)
        .with_demon_allow_legacy_ctr(true);
    let port = available_port()?;
    let client = Client::new();

    manager.create(http_listener("edge-http-probe-limit", port)).await?;
    manager.start("edge-http-probe-limit").await?;
    wait_for_listener(port, false).await?;

    // Send MAX_DEMON_INIT_ATTEMPTS_PER_IP probes with *different* unknown agent IDs from the
    // same source IP. Each must return 404 and consume one slot from the shared per-IP budget.
    for i in 0..MAX_DEMON_INIT_ATTEMPTS_PER_IP {
        let agent_id = 0xCAFE_0000_u32 + i;
        let resp = client
            .post(format!("http://127.0.0.1:{port}/"))
            .body(valid_demon_request_body(agent_id))
            .send()
            .await?;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "probe {i} should return 404 (unknown agent)"
        );
    }

    // The (MAX+1)-th probe — with yet another random agent_id — must also return 404.
    // It is silently dropped by the per-IP limiter (no 429 to avoid leaking rate-limit state
    // to unauthenticated sources).
    let limited = client
        .post(format!("http://127.0.0.1:{port}/"))
        .body(valid_demon_request_body(0xDEAD_BEEF))
        .send()
        .await?;
    assert_eq!(
        limited.status(),
        StatusCode::NOT_FOUND,
        "unknown-agent probe exceeding per-IP limit must return 404"
    );

    manager.stop("edge-http-probe-limit").await?;
    Ok(())
}
