use super::super::MAX_AGENT_MESSAGE_LEN;
use super::*;
use axum::http::StatusCode;
use red_cell_common::HttpListenerResponseConfig;

#[tokio::test]
async fn http_listener_returns_fake_404_for_non_matching_requests()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let manager = ListenerManager::new(database.clone(), registry, events, sockets);
    let port = available_port()?;
    let agent_id = 0x1234_5678;
    let config = ListenerConfig::from(HttpListenerConfig {
        name: "edge-http".to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["127.0.0.1".to_owned()],
        host_bind: "127.0.0.1".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: port,
        port_conn: Some(port),
        method: Some("POST".to_owned()),
        behind_redirector: false,
        trusted_proxy_peers: Vec::new(),
        user_agent: Some("Agent-UA".to_owned()),
        headers: vec!["Accept-Encoding: gzip".to_owned(), "X-Auth: 123".to_owned()],
        uris: vec!["/submit".to_owned()],
        host_header: None,
        secure: false,
        cert: None,
        response: Some(HttpListenerResponseConfig {
            headers: vec!["Server: ExampleFront".to_owned(), "Content-Type: text/plain".to_owned()],
            body: Some("decoy".to_owned()),
        }),
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        suppress_opsec_warnings: true,
    });

    manager.create(config).await?;
    manager.start("edge-http").await?;
    wait_for_listener(port, false).await?;

    let client = Client::new();

    let invalid = client.get(format!("http://127.0.0.1:{port}/nope")).send().await?;
    assert_eq!(invalid.status(), StatusCode::NOT_FOUND);
    assert!(
        invalid.headers().get("x-havoc").is_none(),
        "fake 404 must not expose x-havoc fingerprinting header"
    );
    assert_eq!(invalid.text().await?, "decoy");

    let keypair = database.ecdh().get_keypair("edge-http").await?.expect("listener ECDH keypair");
    let (registration, session_key) = ecdh_registration_body(&keypair, agent_id);
    let valid = client
        .post(format!("http://127.0.0.1:{port}/submit"))
        .header("User-Agent", "Agent-UA")
        .header("X-Auth", "123")
        .body(registration)
        .send()
        .await?;
    assert_eq!(valid.status(), StatusCode::OK);
    assert_eq!(
        valid.headers().get("server").and_then(|value| value.to_str().ok()),
        Some("ExampleFront")
    );
    let (_, parsed_agent_id) = red_cell_common::crypto::ecdh::parse_registration_response(
        &session_key,
        &valid.bytes().await?,
    )?;
    assert_eq!(parsed_agent_id, agent_id);

    manager.stop("edge-http").await?;
    Ok(())
}

#[tokio::test]
async fn http_listener_binds_and_serves_ipv6_loopback() -> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let manager = ListenerManager::new(database, registry, events, sockets);

    // 部分环境禁用 IPv6 loopback：绑定失败时跳过，不误报失败。
    let probe = match std::net::TcpListener::bind("[::1]:0") {
        Ok(listener) => listener,
        Err(_) => return Ok(()),
    };
    let port = probe.local_addr()?.port();
    drop(probe);

    let config = ListenerConfig::from(HttpListenerConfig {
        name: "edge-http-v6".to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["[::1]".to_owned()],
        host_bind: "::1".to_owned(), // 裸 IPv6 也应由监听层自动补方括号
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
        response: Some(HttpListenerResponseConfig {
            headers: vec!["Server: V6Front".to_owned()],
            body: Some("ipv6-ok".to_owned()),
        }),
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        suppress_opsec_warnings: true,
    });
    manager.create(config).await?;
    manager.start("edge-http-v6").await?;

    let client = Client::new();
    let url = format!("http://[::1]:{port}/");
    let mut response = None;
    for _ in 0..50 {
        match client.get(&url).send().await {
            Ok(value) => {
                response = Some(value);
                break;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
        }
    }
    let response = response.ok_or("IPv6 listener did not become ready")?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response.headers().get("server").and_then(|value| value.to_str().ok()),
        Some("V6Front")
    );
    assert_eq!(response.text().await?, "ipv6-ok");
    manager.stop("edge-http-v6").await?;
    Ok(())
}

#[tokio::test]
async fn https_listener_generates_tls_and_accepts_requests()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let manager = ListenerManager::new(database.clone(), registry, events, sockets);
    let port = available_port()?;
    let agent_id = 1;
    let config = ListenerConfig::from(HttpListenerConfig {
        name: "edge-https".to_owned(),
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
        response: Some(HttpListenerResponseConfig {
            headers: vec!["Server: TLSFront".to_owned()],
            body: Some("tls".to_owned()),
        }),
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        suppress_opsec_warnings: true,
    });

    manager.create(config).await?;
    manager.start("edge-https").await?;
    wait_for_listener(port, true).await?;

    let client = Client::builder().danger_accept_invalid_certs(true).build()?;
    let keypair = database.ecdh().get_keypair("edge-https").await?.expect("listener ECDH keypair");
    let (registration, session_key) = ecdh_registration_body(&keypair, agent_id);
    let response =
        client.post(format!("https://127.0.0.1:{port}/")).body(registration).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("server").and_then(|value| value.to_str().ok()),
        Some("TLSFront")
    );
    let (_, parsed_agent_id) = red_cell_common::crypto::ecdh::parse_registration_response(
        &session_key,
        &response.bytes().await?,
    )?;
    assert_eq!(parsed_agent_id, agent_id);

    manager.stop("edge-https").await?;
    Ok(())
}

#[tokio::test]
async fn http_listener_returns_fake_404_for_invalid_demon_callback_body()
-> Result<(), Box<dyn std::error::Error>> {
    let manager = manager().await?;
    let port = available_port()?;
    manager.create(http_listener("edge-http-invalid", port)).await?;
    manager.start("edge-http-invalid").await?;
    wait_for_listener(port, false).await?;

    let client = Client::new();

    let too_short =
        client.post(format!("http://127.0.0.1:{port}/")).body(vec![0_u8; 8]).send().await?;
    assert_eq!(too_short.status(), StatusCode::NOT_FOUND);

    let mut invalid_magic = valid_demon_request_body(0x0102_0304);
    invalid_magic[4..8].copy_from_slice(&0xFEED_FACE_u32.to_be_bytes());
    let invalid_magic =
        client.post(format!("http://127.0.0.1:{port}/")).body(invalid_magic).send().await?;
    assert_eq!(invalid_magic.status(), StatusCode::NOT_FOUND);

    manager.stop("edge-http-invalid").await?;
    Ok(())
}

#[tokio::test]
async fn http_listener_rejects_oversized_request_body() -> Result<(), Box<dyn std::error::Error>> {
    let manager = manager().await?;
    let port = available_port()?;
    manager.create(http_listener("edge-http-oversize", port)).await?;
    manager.start("edge-http-oversize").await?;
    wait_for_listener(port, false).await?;

    let oversized = vec![0xAA_u8; MAX_AGENT_MESSAGE_LEN + 1];
    // Windows TCP 语义差异：服务端在客户端发完超大 body 之前就关闭连接，
    // 关闭产生的 RST 可能让客户端读不到 404 响应而直接收到连接中止
    // （os error 10053）。两种表现都是"超大请求被拒"，都算通过。
    match Client::new().post(format!("http://127.0.0.1:{port}/")).body(oversized).send().await {
        Ok(response) => assert_eq!(response.status(), StatusCode::NOT_FOUND),
        Err(error) => assert!(
            error.is_request() || error.is_body() || error.is_connect(),
            "oversized request must be rejected with a 404 or a connection error, got {error}"
        ),
    }

    manager.stop("edge-http-oversize").await?;
    Ok(())
}
