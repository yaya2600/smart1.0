//! TLS 证书指纹固定（certificate pinning）。
//!
//! 与 `client-cli` 的 `--cert-fingerprint` 行为保持一致：只比较服务端
//! **叶子证书**的 SHA-256 指纹，不依赖系统根证书，也不关闭证书校验。
//! 自签 teamserver 必须走这条路径，否则 `red-cell-mcp` 只能连公网 CA
//! 签发的证书，实际部署会直接报“连接 teamserver 失败”。

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::error::ToolError;

/// 归一化后的 SHA-256 指纹长度：32 字节 = 64 个十六进制字符。
const FINGERPRINT_HEX_LEN: usize = 64;

/// 计算 DER 证书的 SHA-256 指纹，输出小写十六进制、不带分隔符。
#[must_use]
pub fn certificate_fingerprint(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 归一化指纹：剔除冒号与空白并转小写。
///
/// 运维常从 `openssl x509 -fingerprint -sha256` 复制带冒号、大写的指纹，
/// 这里统一口径，避免“看起来一样却校验失败”。
fn normalize_fingerprint(raw: &str) -> String {
    raw.chars()
        .filter(|value| !value.is_whitespace() && *value != ':')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// 校验并返回归一化指纹；格式不对在发起握手前就报错。
fn validate_fingerprint(raw: &str) -> Result<String, ToolError> {
    let normalized = normalize_fingerprint(raw);
    let is_hex =
        normalized.chars().all(|value| value.is_ascii_digit() || ('a'..='f').contains(&value));
    if normalized.len() != FINGERPRINT_HEX_LEN || !is_hex {
        return Err(ToolError::invalid_args(format!(
            "证书指纹 {raw:?} 非法：需要 64 个十六进制字符，允许带冒号与空白"
        )));
    }
    Ok(normalized)
}

/// 按固定指纹构建 rustls 客户端配置（叶子证书匹配）。
pub fn build_pinned_config(raw: &str) -> Result<ClientConfig, ToolError> {
    let expected = validate_fingerprint(raw)?;
    let provider = rustls::crypto::ring::default_provider();
    let verifier = Arc::new(PinnedFingerprintVerifier { expected, provider: provider.clone() });

    ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| ToolError::server_error(format!("TLS 协议配置失败：{error}")))
        .map(|builder| {
            builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth()
        })
}

/// 只认固定 SHA-256 指纹的证书校验器。
///
/// 握手签名仍交给 rustls 的标准实现验证，这里只替换“证书链是否可信”
/// 的判断，不做任何降级（不支持接受任意证书）。
#[derive(Debug)]
struct PinnedFingerprintVerifier {
    /// 期望的叶子证书 SHA-256 指纹（小写十六进制）。
    expected: String,
    /// 签名算法提供者，与 reqwest 使用的 rustls 后端一致。
    provider: rustls::crypto::CryptoProvider,
}

impl ServerCertVerifier for PinnedFingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = certificate_fingerprint(end_entity.as_ref());
        if actual == self.expected {
            return Ok(ServerCertVerified::assertion());
        }
        tracing::warn!(expected = %self.expected, actual = %actual, "TLS 证书指纹不匹配");
        Err(rustls::Error::General(format!(
            "证书指纹不匹配：期望 {}，服务端叶子证书是 {}",
            self.expected, actual
        )))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use rustls::client::danger::ServerCertVerifier as _;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

    use super::{PinnedFingerprintVerifier, build_pinned_config, certificate_fingerprint};

    /// 任意 DER 字节即可：校验器只对字节做哈希，不解析证书结构。
    fn dummy_cert(seed: u8) -> Vec<u8> {
        vec![seed, 0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03]
    }

    #[test]
    fn certificate_fingerprint_is_lowercase_hex() {
        let fingerprint = certificate_fingerprint(&[0u8; 32]);
        assert_eq!(fingerprint.len(), 64);
        assert!(
            fingerprint.chars().all(|value| value.is_ascii_digit() || ('a'..='f').contains(&value))
        );
    }

    #[test]
    fn build_config_accepts_colon_and_uppercase_pin() {
        let cert = dummy_cert(1);
        let plain = certificate_fingerprint(&cert);
        let openssl_style = plain
            .to_ascii_uppercase()
            .chars()
            .collect::<Vec<_>>()
            .chunks(2)
            .map(|pair| pair.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join(":");
        assert!(build_pinned_config(&openssl_style).is_ok());
    }

    #[test]
    fn build_config_rejects_malformed_pin() {
        let error = build_pinned_config("not-a-fingerprint").err();
        assert_eq!(error.map(|value| value.code), Some(crate::error::ErrorCode::InvalidArgs));
    }

    #[test]
    fn verifier_accepts_matching_leaf_and_rejects_other() {
        let provider = rustls::crypto::ring::default_provider();
        let leaf = dummy_cert(2);
        let expected = certificate_fingerprint(&leaf);
        let verifier = PinnedFingerprintVerifier { expected, provider };
        let server_name = ServerName::try_from("ts.example.com").unwrap_or_else(|_| unreachable!());

        assert!(
            verifier
                .verify_server_cert(
                    &CertificateDer::from(leaf.clone()),
                    &[],
                    &server_name,
                    &[],
                    UnixTime::now()
                )
                .is_ok()
        );
        assert!(
            verifier
                .verify_server_cert(
                    &CertificateDer::from(dummy_cert(3)),
                    &[],
                    &server_name,
                    &[],
                    UnixTime::now()
                )
                .is_err()
        );
    }
}
