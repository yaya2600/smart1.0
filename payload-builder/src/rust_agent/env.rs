//! Bake-time environment variable construction and inherited-env scrubbing
//! for Rust-based agents (Phantom, Specter).

use base64::Engine as _;
use tokio::process::Command;

use red_cell_common::ListenerConfig;
use red_cell_common::config::DemonConfig;

use super::super::{
    PayloadBuildError,
    config_values::{parse_kill_date, parse_working_hours},
};
use super::url::rust_agent_callback_url;

/// Suffixes after `PHANTOM_` / `SPECTER_` that are read via `option_env!` or
/// `parse_compile_env` in `agent/phantom` and `agent/specter` `config.rs`
/// (keep in sync with those crates when adding new bake-time env vars).
pub(super) const RUST_AGENT_BAKE_ENV_SUFFIXES: &[&str] = &[
    "AMSI_ETW",
    "CALLBACK_URL",
    "INIT_SECRET",
    "INIT_SECRET_VERSION",
    "KILL_DATE",
    "LISTENER_PUB_KEY",
    "PINNED_CERT_PEM",
    "SLEEP_DELAY_MS",
    "SLEEP_JITTER",
    "USER_AGENT",
    "WORKING_HOURS",
];

/// Remove compile-time bake variables for `env_prefix` from a `cargo` command
/// so the parent (teamserver) process cannot leak `PHANTOM_*` / `SPECTER_*`
/// into `rustc` when this build does not set them in [`rust_agent_env_vars`].
pub(super) fn clear_inherited_rust_agent_bake_env(cmd: &mut Command, env_prefix: &str) {
    for suffix in RUST_AGENT_BAKE_ENV_SUFFIXES {
        cmd.env_remove(format!("{env_prefix}_{suffix}"));
    }
}

/// Read the pinned TLS certificate PEM when an HTTP listener has TLS paths configured.
///
/// Returns `Ok(None)` when there is no cert to load (non-HTTP listener, or HTTP without TLS).
/// If a cert path is configured and cannot be read, returns [`PayloadBuildError::Io`]
/// so Phantom/Specter builds never degrade to "no pinning" due to filesystem errors.
pub(super) async fn pinned_cert_pem_for_rust_listener(
    listener: &ListenerConfig,
) -> Result<Option<String>, PayloadBuildError> {
    // P2 精简后 ListenerConfig 只有 Http 一个变体，无需再兜非 HTTP 分支。
    let ListenerConfig::Http(http) = listener;
    match &http.cert {
        Some(tls) => Ok(Some(
            tokio::fs::read_to_string(&tls.cert).await.map_err(|err| {
                PayloadBuildError::Io(std::io::Error::new(
                    err.kind(),
                    format!(
                        "failed to read listener TLS cert PEM at {} for Rust-agent payload build: {err}",
                        tls.cert
                    ),
                ))
            })?,
        )),
        None => Ok(None),
    }
}

/// Build the full set of `cargo build` environment variables that configure a
/// Phantom/Specter binary for `listener` and `demon`.
///
/// Each entry becomes a `{PREFIX}_{FIELD}` variable baked into the agent at
/// compile time via `option_env!()` in the agent's `Config::default()` impl.
/// Companion to the agent-side work in commit `ed425a37`.
pub(super) fn rust_agent_env_vars(
    listener: &ListenerConfig,
    env_prefix: &str,
    demon: &DemonConfig,
    listener_pub_key: Option<[u8; 32]>,
    pinned_cert_pem: Option<String>,
) -> Result<Vec<(String, String)>, PayloadBuildError> {
    let mut env_vars: Vec<(String, String)> = Vec::new();

    env_vars.push((format!("{env_prefix}_CALLBACK_URL"), rust_agent_callback_url(listener)));

    let ListenerConfig::Http(http) = listener;
    if let Some(ua) = &http.user_agent {
        env_vars.push((format!("{env_prefix}_USER_AGENT"), ua.clone()));
    }
    if let Some(pem) = pinned_cert_pem {
        env_vars.push((format!("{env_prefix}_PINNED_CERT_PEM"), pem));
    }

    // Listener ECDH public key.  Encoded as standard base64 (no padding) to
    // match the format expected by `decode_listener_pub_key` in the agent.
    if let Some(pub_key) = listener_pub_key {
        let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(pub_key);
        env_vars.push((format!("{env_prefix}_LISTENER_PUB_KEY"), encoded));
    }

    if let Some(sleep_s) = demon.sleep {
        let ms = sleep_s.saturating_mul(1000);
        env_vars.push((format!("{env_prefix}_SLEEP_DELAY_MS"), ms.to_string()));
    }
    if let Some(jitter) = demon.jitter {
        env_vars.push((format!("{env_prefix}_SLEEP_JITTER"), jitter.to_string()));
    }

    // AMSI/ETW 绕过只对 Windows agent（Specter）有意义。Phantom 跑在 Linux 上，
    // 没有 AMSI/ETW 可绕过，因此不注入，避免生成一条永远不会被读取的配置。
    // Specter 固定 `hwbp`：界面已去掉模式选择，profile / 请求里的值一律不认；
    // 运行期硬件断点装不上会自动降级到内存补丁。
    if env_prefix == "SPECTER" {
        env_vars.push((
            format!("{env_prefix}_AMSI_ETW"),
            super::super::agent_config::SPECTER_AMSI_ETW_MODE.to_owned(),
        ));
    }

    let ListenerConfig::Http(http) = listener;
    let (kill_date_str, working_hours_str) =
        (http.kill_date.as_deref(), http.working_hours.as_deref());
    let kill_date_epoch = parse_kill_date(kill_date_str)?;
    if kill_date_epoch > 0 {
        env_vars.push((format!("{env_prefix}_KILL_DATE"), kill_date_epoch.to_string()));
    }
    let working_hours_packed = parse_working_hours(working_hours_str)?;
    if working_hours_packed != 0 {
        env_vars.push((format!("{env_prefix}_WORKING_HOURS"), working_hours_packed.to_string()));
    }

    Ok(env_vars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::{HttpListenerConfig, ListenerConfig};

    fn http_listener(user_agent: Option<&str>) -> ListenerConfig {
        ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "hardened".to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: vec!["agent.example.com".to_owned()],
            host_bind: "0.0.0.0".to_owned(),
            host_rotation: "round-robin".to_owned(),
            port_bind: 443,
            port_conn: Some(443),
            method: None,
            behind_redirector: false,
            trusted_proxy_peers: Vec::new(),
            user_agent: user_agent.map(str::to_owned),
            headers: Vec::new(),
            uris: Vec::new(),
            host_header: None,
            secure: true,
            cert: None,
            response: None,
            proxy: None,
            ja3_randomize: None,
            suppress_opsec_warnings: true,
        }))
    }

    fn default_demon_config() -> DemonConfig {
        DemonConfig {
            sleep: None,
            jitter: None,
            indirect_syscall: false,
            stack_duplication: false,
            sleep_technique: None,
            proxy_loading: None,
            amsi_etw_patching: None,
            injection: None,
            dotnet_name_pipe: None,
            binary: None,
            trust_x_forwarded_for: false,
            trusted_proxy_peers: Vec::new(),
            heap_enc: true,
            job_execution: red_cell_common::config::JobExecutionMode::Thread,
            stomp_dll: None,
        }
    }

    fn find(env: &[(String, String)], key: &str) -> Option<String> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    // ── RUST_AGENT_BAKE_ENV_SUFFIXES ────────────────────────────────────

    #[test]
    fn rust_agent_bake_env_suffixes_includes_sleep_kill_and_working_hours() {
        let joined = RUST_AGENT_BAKE_ENV_SUFFIXES.join(",");
        assert!(joined.contains("SLEEP_DELAY_MS"));
        assert!(joined.contains("KILL_DATE"));
        assert!(joined.contains("WORKING_HOURS"));
    }

    #[test]
    fn rust_agent_bake_env_suffixes_includes_amsi_etw() {
        // 新增烘焙变量必须同步进清理列表，否则旧 shell 里的值会泄漏进 rustc。
        assert!(RUST_AGENT_BAKE_ENV_SUFFIXES.contains(&"AMSI_ETW"));
    }

    // ── rust_agent_env_vars ────────────────────────────────────

    #[test]
    fn rust_agent_env_vars_bakes_listener_pub_key_when_provided()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let demon = default_demon_config();
        let pub_key: [u8; 32] = [7u8; 32];

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, Some(pub_key), None)?;

        let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(pub_key);
        assert_eq!(find(&env, "PHANTOM_LISTENER_PUB_KEY"), Some(encoded));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_omits_listener_pub_key_when_absent()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "SPECTER", &demon, None, None)?;

        assert_eq!(find(&env, "SPECTER_LISTENER_PUB_KEY"), None);
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_includes_callback_url_and_user_agent()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(Some("Mozilla/5.0 test"));
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        assert_eq!(
            find(&env, "PHANTOM_CALLBACK_URL"),
            Some("https://agent.example.com:443/".to_owned())
        );
        assert_eq!(find(&env, "PHANTOM_USER_AGENT"), Some("Mozilla/5.0 test".to_owned()));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_threads_pinned_cert_pem() -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let demon = default_demon_config();
        let pem = "-----BEGIN CERTIFICATE-----\nMIIBAg==\n-----END CERTIFICATE-----\n";

        let env = rust_agent_env_vars(&listener, "SPECTER", &demon, None, Some(pem.to_owned()))?;

        assert_eq!(find(&env, "SPECTER_PINNED_CERT_PEM"), Some(pem.to_owned()));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_bakes_sleep_and_jitter() -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let mut demon = default_demon_config();
        demon.sleep = Some(10);
        demon.jitter = Some(25);

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        assert_eq!(find(&env, "PHANTOM_SLEEP_DELAY_MS"), Some("10000".to_owned()));
        assert_eq!(find(&env, "PHANTOM_SLEEP_JITTER"), Some("25".to_owned()));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_omits_sleep_when_unset() -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        assert_eq!(find(&env, "PHANTOM_SLEEP_DELAY_MS"), None);
        assert_eq!(find(&env, "PHANTOM_SLEEP_JITTER"), None);
        Ok(())
    }

    fn http_listener_with_kill_date_and_working_hours(
        kill_date: Option<&str>,
        working_hours: Option<&str>,
    ) -> ListenerConfig {
        ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: "timed".to_owned(),
            kill_date: kill_date.map(str::to_owned),
            working_hours: working_hours.map(str::to_owned),
            hosts: vec!["agent.example.com".to_owned()],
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
            suppress_opsec_warnings: true,
        }))
    }

    #[test]
    fn rust_agent_env_vars_bakes_kill_date() -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener_with_kill_date_and_working_hours(Some("1893456000"), None);
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        assert_eq!(find(&env, "PHANTOM_KILL_DATE"), Some("1893456000".to_owned()));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_bakes_working_hours() -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener_with_kill_date_and_working_hours(None, Some("09:00-17:00"));
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        let packed = find(&env, "PHANTOM_WORKING_HOURS");
        assert!(packed.is_some(), "PHANTOM_WORKING_HOURS should be set");
        let packed: i32 = packed.as_deref().map(str::parse).transpose()?.unwrap_or(0);
        assert_ne!(packed, 0);
        assert_eq!((packed >> 22) & 1, 1, "enable bit should be set");
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_omits_kill_date_and_working_hours_when_unset()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        assert_eq!(find(&env, "PHANTOM_KILL_DATE"), None);
        assert_eq!(find(&env, "PHANTOM_WORKING_HOURS"), None);
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_forces_hwbp_for_specter() -> Result<(), Box<dyn std::error::Error>> {
        // profile / 请求里的 patch 不再生效，Specter 恒烘焙 hwbp。
        let listener = http_listener(None);
        let mut demon = default_demon_config();
        demon.amsi_etw_patching = Some("patch".to_owned());

        let env = rust_agent_env_vars(&listener, "SPECTER", &demon, None, None)?;

        assert_eq!(find(&env, "SPECTER_AMSI_ETW"), Some("hwbp".to_owned()));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_bakes_hwbp_for_specter() -> Result<(), Box<dyn std::error::Error>> {
        let listener = http_listener(None);
        let mut demon = default_demon_config();
        demon.amsi_etw_patching = Some("hwbp".to_owned());

        let env = rust_agent_env_vars(&listener, "SPECTER", &demon, None, None)?;

        assert_eq!(find(&env, "SPECTER_AMSI_ETW"), Some("hwbp".to_owned()));
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_omits_amsi_etw_for_phantom() -> Result<(), Box<dyn std::error::Error>> {
        // Phantom 是 Linux agent，没有 AMSI/ETW，不生成无意义变量。
        let listener = http_listener(None);
        let mut demon = default_demon_config();
        demon.amsi_etw_patching = Some("patch".to_owned());

        let env = rust_agent_env_vars(&listener, "PHANTOM", &demon, None, None)?;

        assert_eq!(find(&env, "PHANTOM_AMSI_ETW"), None);
        Ok(())
    }

    #[test]
    fn rust_agent_env_vars_defaults_to_hwbp_for_specter() -> Result<(), Box<dyn std::error::Error>>
    {
        let listener = http_listener(None);
        let demon = default_demon_config();

        let env = rust_agent_env_vars(&listener, "SPECTER", &demon, None, None)?;

        assert_eq!(find(&env, "SPECTER_AMSI_ETW"), Some("hwbp".to_owned()));
        Ok(())
    }
}
