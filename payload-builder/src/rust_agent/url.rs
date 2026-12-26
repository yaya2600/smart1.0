//! Callback URL construction for Rust-based agents.

use red_cell_common::ListenerConfig;

/// Build the callback URL that a Rust agent should use from the listener config.
///
/// P2 精简后监听器只有 HTTP 一种，`ListenerConfig` 单变体可直接解构。
pub(crate) fn rust_agent_callback_url(listener: &ListenerConfig) -> String {
    let ListenerConfig::Http(http) = listener;
    let scheme = if http.secure { "https" } else { "http" };
    let port = http.port_conn.unwrap_or(http.port_bind);
    let host = http.hosts.first().map(|h| h.as_str()).unwrap_or("127.0.0.1");
    // 去掉 hosts 条目里可能带的端口，并把 IPv6 字面量统一成 `[addr]`；
    // 裸 IPv6 直接拼 `http://::1:19100/` 是非法 URL，也会被 `rsplit_once(':')`
    // 误当成端口后缀。
    let host_name = red_cell_common::net::normalize_callback_host(host)
        .unwrap_or_else(|| red_cell_common::net::format_url_host(host));
    // 回调路径必须与监听器配置的第一个 URI 一致：监听器只接受
    // `config.uris` 里列出的路径，固定写 "/" 会让 Phantom/Specter
    // 在配了自定义 URI 的监听器上直接吃 404。未配置 URI 时才退回 "/"。
    let path = http.uris.iter().find(|uri| !uri.is_empty()).map(String::as_str).unwrap_or("/");
    let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
    format!("{scheme}://{host_name}:{port}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::{HttpListenerConfig, ListenerConfig};

    #[test]
    fn rust_agent_callback_url_builds_https_url() -> Result<(), Box<dyn std::error::Error>> {
        let listener = ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "https-listener".to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: vec!["agent.example.com:8443".to_owned()],
            host_bind: "0.0.0.0".to_owned(),
            host_rotation: "round-robin".to_owned(),
            port_bind: 443,
            port_conn: Some(8443),
            method: None,
            behind_redirector: false,
            trusted_proxy_peers: Vec::new(),
            user_agent: None,
            headers: Vec::new(),
            uris: Vec::new(),
            host_header: None,
            secure: true,
            cert: None,
            response: None,
            proxy: None,
            ja3_randomize: None,
            doh_domain: None,
            doh_provider: None,
            suppress_opsec_warnings: true,
        }));
        let url = rust_agent_callback_url(&listener);
        assert_eq!(url, "https://agent.example.com:8443/");
        Ok(())
    }

    #[test]
    fn rust_agent_callback_url_builds_http_url_with_default_port()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "http-listener".to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: vec!["10.0.0.1".to_owned()],
            host_bind: "0.0.0.0".to_owned(),
            host_rotation: "round-robin".to_owned(),
            port_bind: 80,
            port_conn: None,
            method: None,
            behind_redirector: false,
            trusted_proxy_peers: Vec::new(),
            user_agent: None,
            headers: Vec::new(),
            uris: Vec::new(),
            host_header: None,
            secure: false,
            cert: None,
            response: None,
            proxy: None,
            ja3_randomize: None,
            doh_domain: None,
            doh_provider: None,
            suppress_opsec_warnings: true,
        }));
        let url = rust_agent_callback_url(&listener);
        assert_eq!(url, "http://10.0.0.1:80/");
        Ok(())
    }

    #[test]
    fn rust_agent_callback_url_uses_first_configured_uri() -> Result<(), Box<dyn std::error::Error>>
    {
        // 监听器只接受 config.uris 列出的路径，回调 URL 必须带上第一个 URI，
        // 否则 Phantom/Specter 会被 http_request_matches 判为不匹配并收到 404。
        let listener = ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "uri-listener".to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: vec!["47.109.103.59".to_owned()],
            host_bind: "0.0.0.0".to_owned(),
            host_rotation: "round-robin".to_owned(),
            port_bind: 50001,
            port_conn: Some(50001),
            method: None,
            behind_redirector: false,
            trusted_proxy_peers: Vec::new(),
            user_agent: None,
            headers: Vec::new(),
            uris: vec!["/api/v1/checkin".to_owned(), "/api/v1/task".to_owned()],
            host_header: None,
            secure: false,
            cert: None,
            response: None,
            proxy: None,
            ja3_randomize: None,
            doh_domain: None,
            doh_provider: None,
            suppress_opsec_warnings: true,
        }));
        assert_eq!(rust_agent_callback_url(&listener), "http://47.109.103.59:50001/api/v1/checkin");
        Ok(())
    }

    #[test]
    fn rust_agent_callback_url_skips_empty_uri_entries() -> Result<(), Box<dyn std::error::Error>> {
        // profile 里可能出现空 URI（默认值），此时应跳过它而不是生成 "//"。
        let listener = ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "empty-uri-listener".to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: vec!["10.0.0.2".to_owned()],
            host_bind: "0.0.0.0".to_owned(),
            host_rotation: "round-robin".to_owned(),
            port_bind: 8080,
            port_conn: None,
            method: None,
            behind_redirector: false,
            trusted_proxy_peers: Vec::new(),
            user_agent: None,
            headers: Vec::new(),
            uris: vec![String::new(), "beacon".to_owned()],
            host_header: None,
            secure: false,
            cert: None,
            response: None,
            proxy: None,
            ja3_randomize: None,
            doh_domain: None,
            doh_provider: None,
            suppress_opsec_warnings: true,
        }));
        assert_eq!(rust_agent_callback_url(&listener), "http://10.0.0.2:8080/beacon");
        Ok(())
    }

    #[test]
    fn rust_agent_callback_url_brackets_ipv6_hosts() -> Result<(), Box<dyn std::error::Error>> {
        for host in ["::1", "[::1]", "[::1]:19100", "2001:db8::1"] {
            let listener = ListenerConfig::Http(Box::new(HttpListenerConfig {
                name: "ipv6-listener".to_owned(),
                kill_date: None,
                working_hours: None,
                hosts: vec![host.to_owned()],
                host_bind: "[::]".to_owned(),
                host_rotation: "round-robin".to_owned(),
                port_bind: 19100,
                port_conn: Some(19100),
                method: None,
                behind_redirector: false,
                trusted_proxy_peers: Vec::new(),
                user_agent: None,
                headers: Vec::new(),
                uris: Vec::new(),
                host_header: None,
                secure: false,
                cert: None,
                response: None,
                proxy: None,
                ja3_randomize: None,
                doh_domain: None,
                doh_provider: None,
                suppress_opsec_warnings: true,
            }));
            let url = rust_agent_callback_url(&listener);
            let expected_host = if host.contains("2001") { "[2001:db8::1]" } else { "[::1]" };
            assert_eq!(url, format!("http://{expected_host}:19100/"));
        }
        Ok(())
    }

    #[test]
    fn rust_agent_callback_url_falls_back_to_localhost_when_no_hosts()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "empty-hosts".to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: Vec::new(),
            host_bind: "0.0.0.0".to_owned(),
            host_rotation: "round-robin".to_owned(),
            port_bind: 443,
            port_conn: Some(443),
            method: None,
            behind_redirector: false,
            trusted_proxy_peers: Vec::new(),
            user_agent: None,
            headers: Vec::new(),
            uris: Vec::new(),
            host_header: None,
            secure: true,
            cert: None,
            response: None,
            proxy: None,
            ja3_randomize: None,
            doh_domain: None,
            doh_provider: None,
            suppress_opsec_warnings: true,
        }));
        let url = rust_agent_callback_url(&listener);
        assert_eq!(url, "https://127.0.0.1:443/");
        Ok(())
    }
}
