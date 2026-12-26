use sha2::{Digest, Sha256};

use super::super::PayloadBuildError;
use super::define_utils::{format_config_bytes, validate_define};

/// Generate the compiler defines that enable ECDH session key exchange in Archon.
///
/// Produces two defines:
/// - `ARCHON_ECDH_MODE` — activates the `#ifdef ARCHON_ECDH_MODE` code paths.
/// - `ARCHON_LISTENER_PUBKEY={0x..,...}` — embeds the 32-byte X25519 public
///   key so the agent can compute the ECDH shared secret without any plaintext
///   key material in the init packet.
pub(in super::super) fn archon_ecdh_defines(
    pub_key: &[u8; 32],
) -> Result<Vec<String>, PayloadBuildError> {
    let mode_define = "ARCHON_ECDH_MODE".to_owned();
    validate_define(&mode_define)?;
    let key_define = format!("ARCHON_LISTENER_PUBKEY={{{}}}", format_config_bytes(pub_key));
    validate_define(&key_define)?;
    Ok(vec![mode_define, key_define])
}

/// Returns `Some("ARCHON_HTTP_LOG")` when the `ARCHON_HTTP_LOG` environment
/// variable is set to a non-empty value, signalling that the operator wants
/// WinHTTP step logging enabled in this build.  Returns `None` by default so
/// production payloads do not write forensic artifacts (`archon-http.txt`) to
/// disk on the target.
///
/// To enable: `ARCHON_HTTP_LOG=1 red-cell …` (or export it in the shell).
pub(in super::super) fn archon_http_log_define() -> Option<String> {
    std::env::var_os("ARCHON_HTTP_LOG")
        .filter(|v| !v.is_empty())
        .map(|_| "ARCHON_HTTP_LOG".to_owned())
}

/// Archon magic 派生使用的域分隔前缀。
///
/// 改变这个值会让所有已缓存的 Archon 产物失效（magic 变化 → 编译输入变化），
/// 因此只在确实需要轮换派生算法时才修改。
const ARCHON_MAGIC_SEED_DOMAIN: &[u8] = b"red-cell/archon-magic/v1";

/// Demon 包头使用的固定魔数（`0xDEADBEEF`，见 Demon 协议文档）。
///
/// Archon 的 magic 必须避开该值，否则包头会被 teamserver 当成 Demon 流量解析。
const DEMON_PACKET_MAGIC: u32 = 0xDEAD_BEEF;

/// 由构建输入确定性派生 Archon 包头 magic，返回 `-D` define 与原始 `u32`。
///
/// 历史背景：早期实现每次构建都用 `getrandom` 取随机值，导致同一份配置永远
/// 无法命中载荷缓存（Archon 单次编译 60–220 s）。但 teamserver 只在 agent
/// 记录里写家族标记 `archon_magic = Some(0)`，注册与后续解析都不校验真实值，
/// 所以把 magic 改成「由构建输入派生」不影响协议兼容性。
///
/// 派生规则：`SHA-256(域前缀 ‖ seed ‖ 计数器)` 取前 4 字节大端序；若结果等于
/// [`DEMON_PACKET_MAGIC`] 则计数器加一重算（概率约 2^-32）。因此：
/// - 同一份配置（listener、agent 配置、架构、格式）→ 同一 magic → 字节级可复用缓存；
/// - 配置变化 → magic 随之变化，不同样本不会共享魔数。
///
/// 代价：同一配置的多次构建共享 magic，不再满足「每次构建唯一」。若需要每次
/// 构建都用全新 magic，必须放弃该格式的缓存（例如 DLL / 反射 DLL 仍走随机导出名）。
pub(in super::super) fn archon_magic_from_seed(
    seed: &[u8],
) -> Result<(String, u32), PayloadBuildError> {
    if seed.is_empty() {
        return Err(PayloadBuildError::InvalidRequest {
            message: "Archon magic seed must not be empty".to_owned(),
        });
    }
    for counter in 0u32..=u32::MAX {
        let mut hasher = Sha256::new();
        hasher.update(ARCHON_MAGIC_SEED_DOMAIN);
        hasher.update(b"\x00");
        hasher.update(seed);
        hasher.update(counter.to_be_bytes());
        let digest = hasher.finalize();
        let magic = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        if magic != DEMON_PACKET_MAGIC {
            let define = format!("ARCHON_MAGIC_VALUE=0x{magic:08X}");
            validate_define(&define)?;
            return Ok((define, magic));
        }
    }
    // 理论上不可达：需要 SHA-256 对每个计数器都映射到 0xDEADBEEF。
    Err(PayloadBuildError::ToolchainUnavailable {
        message: "failed to derive an Archon magic distinct from 0xDEADBEEF".to_owned(),
    })
}

/// Generate a random Archon DLL export name and return the corresponding `-D`
/// define string together with the identifier itself.
///
/// The identifier has the form `Arc<16 random hex digits>` (e.g. `Arc3f8b1a…`)
/// which is always a valid C identifier regardless of compiler flags.  The
/// define is injected as `-DDEMON_EXPORT_NAME=<id>` so the C compiler sets the
/// DLL export name in `MainDll.c` to the generated identifier rather than the
/// well-known `Start` name that is flagged by file scanners as a Havoc signature.
///
/// The returned identifier string is stored in the `PayloadArtifact` so the
/// payload generator can record which export to invoke.
pub(in super::super) fn generate_archon_export_name() -> Result<(String, String), PayloadBuildError>
{
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| PayloadBuildError::ToolchainUnavailable {
        message: format!("failed to generate random Archon export name: {e}"),
    })?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let identifier = format!("Arc{hex}");
    let define = format!("DEMON_EXPORT_NAME={identifier}");
    validate_define(&define)?;
    Ok((define, identifier))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archon_ecdh_defines_produces_mode_flag() -> Result<(), Box<dyn std::error::Error>> {
        let key = [0u8; 32];
        let defines = archon_ecdh_defines(&key)?;
        assert!(
            defines.iter().any(|d| d == "ARCHON_ECDH_MODE"),
            "ARCHON_ECDH_MODE define missing; got: {defines:?}"
        );
        Ok(())
    }

    #[test]
    fn archon_ecdh_defines_embeds_pubkey_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let mut key = [0u8; 32];
        key[0] = 0xAB;
        key[31] = 0xCD;
        let defines = archon_ecdh_defines(&key)?;
        let key_define = defines
            .iter()
            .find(|d| d.starts_with("ARCHON_LISTENER_PUBKEY="))
            .expect("ARCHON_LISTENER_PUBKEY define missing");
        assert!(key_define.contains("0xab"), "first byte 0xab not found in define: {key_define}");
        assert!(key_define.contains("0xcd"), "last byte 0xcd not found in define: {key_define}");
        assert!(
            key_define.starts_with("ARCHON_LISTENER_PUBKEY={"),
            "define should use C array initialiser syntax"
        );
        assert!(key_define.ends_with('}'), "define should end with closing brace");
        Ok(())
    }

    #[test]
    fn archon_ecdh_defines_returns_exactly_two_defines() -> Result<(), Box<dyn std::error::Error>> {
        let key = [0xFFu8; 32];
        let defines = archon_ecdh_defines(&key)?;
        assert_eq!(defines.len(), 2, "expected exactly [ARCHON_ECDH_MODE, ARCHON_LISTENER_PUBKEY]");
        Ok(())
    }

    #[test]
    fn archon_ecdh_defines_key_has_32_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let key = [0x12u8; 32];
        let defines = archon_ecdh_defines(&key)?;
        let key_define = defines
            .iter()
            .find(|d| d.starts_with("ARCHON_LISTENER_PUBKEY="))
            .expect("ARCHON_LISTENER_PUBKEY define missing");
        // Count occurrences of "0x" — should be 32 (one per byte).
        let count = key_define.matches("0x").count();
        assert_eq!(
            count, 32,
            "expected 32 byte values in define, got {count}; define: {key_define}"
        );
        Ok(())
    }

    #[test]
    fn archon_magic_from_seed_is_deterministic() -> Result<(), Box<dyn std::error::Error>> {
        let seed = b"archon-seed-demo";
        let (define_a, magic_a) = archon_magic_from_seed(seed)?;
        let (define_b, magic_b) = archon_magic_from_seed(seed)?;
        assert_eq!(magic_a, magic_b, "同一 seed 必须得到同一个 magic");
        assert_eq!(define_a, define_b, "同一 seed 必须得到同一个 define");
        assert_eq!(define_a, format!("ARCHON_MAGIC_VALUE=0x{magic_a:08X}"));
        Ok(())
    }

    #[test]
    fn archon_magic_from_seed_differs_for_different_seeds() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut seen = std::collections::HashSet::new();
        for i in 0..64u8 {
            let (_define, magic) = archon_magic_from_seed(&[i, 0x5A, 0xC3])?;
            assert!(seen.insert(magic), "不同 seed 产生了相同 magic: 0x{magic:08X} (i={i})");
        }
        Ok(())
    }

    #[test]
    fn archon_magic_from_seed_never_returns_demon_magic() -> Result<(), Box<dyn std::error::Error>>
    {
        for i in 0..1024u32 {
            let (_define, magic) = archon_magic_from_seed(&i.to_be_bytes())?;
            assert_ne!(magic, DEMON_PACKET_MAGIC, "派生结果不得等于 Demon 包头魔数");
        }
        Ok(())
    }

    #[test]
    fn archon_magic_from_seed_rejects_empty_seed() {
        let err = archon_magic_from_seed(b"").expect_err("空 seed 必须被拒绝");
        assert!(matches!(err, PayloadBuildError::InvalidRequest { .. }));
    }

    #[test]
    fn generate_archon_export_name_produces_valid_c_identifier() {
        let (define, name) = generate_archon_export_name().expect("should not fail");
        // Identifier must start with a letter (C standard).
        let first = name.chars().next().expect("identifier must be non-empty");
        assert!(first.is_ascii_alphabetic(), "identifier must start with a letter; got: {name}");
        // All remaining characters must be alphanumeric or underscore.
        assert!(
            name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "identifier contains invalid characters: {name}"
        );
        // Define must be `DEMON_EXPORT_NAME=<identifier>`.
        assert_eq!(define, format!("DEMON_EXPORT_NAME={name}"));
    }

    #[test]
    fn generate_archon_export_name_has_arc_prefix() {
        let (_define, name) = generate_archon_export_name().expect("should not fail");
        assert!(name.starts_with("Arc"), "export name should start with 'Arc'; got: {name}");
    }

    #[test]
    fn generate_archon_export_name_is_unique_across_calls() {
        let (_d1, n1) = generate_archon_export_name().expect("call 1");
        let (_d2, n2) = generate_archon_export_name().expect("call 2");
        // Two independent calls should produce different identifiers (with overwhelming probability).
        assert_ne!(n1, n2, "two export name generations returned the same identifier");
    }

    #[test]
    fn generate_archon_export_name_never_equals_start() {
        for _ in 0..100 {
            let (_define, name) = generate_archon_export_name().expect("should not fail");
            assert_ne!(name, "Start", "export name must not be the well-known 'Start' identifier");
        }
    }

    #[test]
    fn archon_http_log_define_off_when_var_absent() {
        temp_env::with_var_unset("ARCHON_HTTP_LOG", || {
            assert!(
                archon_http_log_define().is_none(),
                "ARCHON_HTTP_LOG define must be absent when env var is unset"
            );
        });
    }

    #[test]
    fn archon_http_log_define_on_when_var_set() {
        temp_env::with_var("ARCHON_HTTP_LOG", Some("1"), || {
            assert_eq!(
                archon_http_log_define().as_deref(),
                Some("ARCHON_HTTP_LOG"),
                "ARCHON_HTTP_LOG define must be present when env var is non-empty"
            );
        });
    }

    #[test]
    fn archon_http_log_define_off_when_var_empty() {
        temp_env::with_var("ARCHON_HTTP_LOG", Some(""), || {
            assert!(archon_http_log_define().is_none(), "empty string must be treated as unset");
        });
    }
}
