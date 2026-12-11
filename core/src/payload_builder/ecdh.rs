use base64::Engine as _;
use red_cell_common::ListenerConfig;

use crate::database::Database;

/// 为 Archon / Phantom / Specter 载荷返回需要注入的监听器 X25519 公钥。
///
/// 所有 HTTP(S) 监听器统一启用 ECDH + AES-256-GCM 传输，不再区分旧版 Demon `legacy_mode`。
pub async fn ecdh_pub_key_for_archon_build(
    agent_type: &str,
    listener_config: &ListenerConfig,
    listener_name: &str,
    database: &Database,
) -> Result<Option<[u8; 32]>, String> {
    let needs_ecdh = agent_type.eq_ignore_ascii_case("Archon")
        || agent_type.eq_ignore_ascii_case("Phantom")
        || agent_type.eq_ignore_ascii_case("Specter");
    let is_http = matches!(listener_config, ListenerConfig::Http(_));

    if !needs_ecdh || !is_http {
        return Ok(None);
    }

    match database.ecdh().get_or_create_keypair(listener_name).await {
        Ok(kp) => {
            tracing::debug!(
                listener = listener_name,
                agent_type,
                public_key = %base64::engine::general_purpose::STANDARD.encode(kp.public_bytes),
                "injecting ECDH public key into agent build"
            );
            Ok(Some(kp.public_bytes))
        }
        Err(err) => {
            tracing::error!(
                listener = listener_name,
                agent_type,
                error = %err,
                "failed to load ECDH keypair for agent build — refusing to build without ECDH"
            );
            Err(format!("failed to load ECDH keypair for listener '{}': {err}", listener_name))
        }
    }
}
