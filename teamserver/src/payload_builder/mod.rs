//! 过渡期转发层（P1c-1）。
//!
//! payload 构建实现已整体迁入 `smartlink-core::payload_builder`，本模块只做再导出，
//! 让 teamserver 既有的 `crate::payload_builder::*` 调用点保持不动。
//! 待 P3 把 teamserver 的业务装进 `Core` 后，整个目录随 teamserver 一起删除。

pub use smartlink_core::payload_builder::*;

/// 过渡期 ECDH 适配。
///
/// `smartlink_core::payload_builder::ecdh` 绑定的是 core 自己的 `Database`，
/// 而 teamserver 仍在用本 crate 的 `Database` 副本（两者是不同 crate 的不同类型，
/// 无法互传引用）。因此这里保留一份等价实现，只服务 teamserver 的调用点；
/// teamserver 退役后本模块一并消失，不存在第二份长期实现。
pub mod ecdh {
    use base64::Engine as _;
    use red_cell_common::ListenerConfig;

    use crate::database::Database;

    /// 取（首次使用时生成）listener 的 X25519 公钥，供 Archon/Phantom/Specter 构建注入。
    ///
    /// 返回 `None` 表示该组合不需要 ECDH：非 Rust/Archon 系 agent，或 legacy HTTP 监听器。
    pub async fn ecdh_pub_key_for_archon_build(
        agent_type: &str,
        listener_config: &ListenerConfig,
        listener_name: &str,
        database: &Database,
    ) -> Result<Option<[u8; 32]>, String> {
        let needs_ecdh = agent_type.eq_ignore_ascii_case("Archon")
            || agent_type.eq_ignore_ascii_case("Phantom")
            || agent_type.eq_ignore_ascii_case("Specter");
        let is_non_legacy_http = matches!(
            listener_config,
            ListenerConfig::Http(http) if !http.legacy_mode
        );

        if !needs_ecdh || !is_non_legacy_http {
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
                Err(format!(
                    "failed to load ECDH keypair for listener '{}': {err}",
                    listener_name
                ))
            }
        }
    }
}
