//! master 侧的 TLS 证书指纹固定。
//!
//! 历史实现通过 `danger_accept_invalid_certs` 关闭全部校验，任何自签证书
//! 都能冒充 teamserver。这里改为：配置了 SHA-256 指纹时只接受该叶子证书，
//! 未配置指纹时退回系统 CA 校验，不再存在“无条件信任”分支。
//!
//! 指纹格式与 `red-cell-cli --cert-fingerprint` 保持一致：64 位十六进制，
//! 允许从 `openssl x509 -fingerprint -sha256` 复制的冒号与空白。

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tracing::warn;

/// SHA-256 指纹归一化后的十六进制字符数：32 字节 × 2。
const FINGERPRINT_HEX_LEN: usize = 64;

/// 计算 DER 证书的 SHA-256 指纹，输出小写十六进制（无分隔符）。
pub(crate) fn certificate_fingerprint(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 去掉冒号与空白并转小写，返回 64 位十六进制指纹。
pub(crate) fn normalize_fingerprint(raw: &str) -> Result<String, String> {
    let normalized = raw
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != ':')
        .collect::<String>()
        .to_ascii_lowercase();
    let is_hex = normalized.chars().all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch));
    if normalized.len() != FINGERPRINT_HEX_LEN || !is_hex {
        return Err(format!(
            "证书指纹格式不正确：需要 64 位十六进制，可包含冒号与空白；收到 `{raw}`"
        ));
    }
    Ok(normalized)
}

/// 用固定指纹构造 rustls 客户端配置。
///
/// 自定义校验器只替换“证书链是否受信任”的判定，TLS 握手签名仍由 rustls
/// 的 ring 后端验证，不会顺带关闭传输完整性。
pub fn build_pinned_client_config(raw_fingerprint: &str) -> Result<ClientConfig, String> {
    let expected_fingerprint = normalize_fingerprint(raw_fingerprint)?;
    let provider = rustls::crypto::ring::default_provider();
    let verifier =
        Arc::new(FingerprintCertVerifier { expected_fingerprint, provider: provider.clone() });

    let builder = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("初始化 TLS 协议版本失败：{error}"))?;
    let mut config =
        builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth();
    // reqwest 只启用了 HTTP/1.1；预配置 rustls 不会自动补 ALPN，
    // 不显式声明时部分服务端会拒绝握手。
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// 只接受叶子证书 SHA-256 等于配置值的校验器。
#[derive(Debug)]
struct FingerprintCertVerifier {
    /// 归一化后的小写十六进制指纹。
    expected_fingerprint: String,
    /// 握手签名校验使用的密码学后端。
    provider: rustls::crypto::CryptoProvider,
}

impl ServerCertVerifier for FingerprintCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = certificate_fingerprint(end_entity.as_ref());
        if actual == self.expected_fingerprint {
            return Ok(ServerCertVerified::assertion());
        }
        warn!(
            expected = %self.expected_fingerprint,
            actual = %actual,
            "TLS 证书指纹不匹配，已拒绝连接"
        );
        Err(rustls::Error::General(format!(
            "证书指纹不匹配：期望 {}，实际 {}",
            self.expected_fingerprint, actual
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
    use super::*;

    /// 固定测试证书字节：证书链解析不在本模块责任内，这里只验证哈希比较。
    fn dummy_cert() -> Vec<u8> {
        b"master-fingerprint-test-cert".to_vec()
    }

    #[test]
    fn normalizes_openssl_colon_and_whitespace() {
        let plain = certificate_fingerprint(&dummy_cert());
        let openssl = plain
            .to_ascii_uppercase()
            .chars()
            .collect::<Vec<_>>()
            .chunks(2)
            .map(|pair| pair.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join(": ");
        assert_eq!(normalize_fingerprint(&openssl).expect("应接受冒号与空白"), plain);
    }

    #[test]
    fn rejects_wrong_length_or_non_hex() {
        assert!(normalize_fingerprint("abc").is_err());
        assert!(normalize_fingerprint(&"z".repeat(FINGERPRINT_HEX_LEN)).is_err());
    }

    #[test]
    fn verifier_accepts_matching_leaf() {
        let cert = dummy_cert();
        let verifier = FingerprintCertVerifier {
            expected_fingerprint: certificate_fingerprint(&cert),
            provider: rustls::crypto::ring::default_provider(),
        };
        let server_name = ServerName::try_from("ts.example.com").expect("测试域名合法");
        let result = verifier.verify_server_cert(
            &CertificateDer::from(cert),
            &[],
            &server_name,
            &[],
            UnixTime::now(),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn verifier_rejects_other_leaf() {
        let verifier = FingerprintCertVerifier {
            expected_fingerprint: "00".repeat(32),
            provider: rustls::crypto::ring::default_provider(),
        };
        let server_name = ServerName::try_from("ts.example.com").expect("测试域名合法");
        let result = verifier.verify_server_cert(
            &CertificateDer::from(dummy_cert()),
            &[],
            &server_name,
            &[],
            UnixTime::now(),
        );
        assert!(result.is_err());
    }
    /// 把 reqwest 的错误链拼成一行；顶层 Display 只给
    /// “error sending request”，真正原因（证书校验失败）在 source 链里。
    fn error_chain(error: &dyn std::error::Error) -> String {
        let mut message = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        message
    }

    /// 真实 teamserver 联调：正确指纹通过，错误指纹必须失败。
    ///
    /// 默认忽略，避免 CI / 离线环境访问外网；手动运行：
    /// `MASTER_TLS_TEST_URL=https://host:50000 MASTER_TLS_TEST_API_KEY=... \
    ///  MASTER_TLS_TEST_FINGERPRINT=... cargo test -p master --lib -- --ignored`
    #[tokio::test]
    #[ignore = "需要真实 teamserver，手动设置 MASTER_TLS_TEST_* 环境变量后运行"]
    async fn pinned_client_accepts_matching_certificate_and_rejects_wrong_one() {
        let base_url = std::env::var("MASTER_TLS_TEST_URL").expect("必须设置 MASTER_TLS_TEST_URL");
        let api_key =
            std::env::var("MASTER_TLS_TEST_API_KEY").expect("必须设置 MASTER_TLS_TEST_API_KEY");
        let fingerprint = std::env::var("MASTER_TLS_TEST_FINGERPRINT")
            .expect("必须设置 MASTER_TLS_TEST_FINGERPRINT");
        let url = format!("{}/api/v1/health", base_url.trim_end_matches('/'));

        let pinned = reqwest::Client::builder()
            .no_proxy()
            .use_preconfigured_tls(
                build_pinned_client_config(&fingerprint).expect("构造固定指纹客户端"),
            )
            .build()
            .expect("构建固定指纹客户端");
        let response = pinned
            .get(&url)
            .header("x-api-key", &api_key)
            .send()
            .await
            .expect("正确指纹必须完成 TLS 握手");
        assert!(response.status().is_success(), "健康检查应返回 2xx");

        let wrong = reqwest::Client::builder()
            .no_proxy()
            .use_preconfigured_tls(
                build_pinned_client_config(&"00".repeat(32)).expect("构造错误指纹客户端"),
            )
            .build()
            .expect("构建错误指纹客户端");
        let error = wrong
            .get(&url)
            .header("x-api-key", &api_key)
            .send()
            .await
            .expect_err("错误指纹必须被拒绝");
        let message = error_chain(&error);
        assert!(message.contains("证书指纹不匹配"), "错误信息应说明指纹不匹配，实际：{message}");

        let system_ca = reqwest::Client::builder().no_proxy().build().expect("构建系统 CA 客户端");
        let error = system_ca
            .get(&url)
            .header("x-api-key", &api_key)
            .send()
            .await
            .expect_err("自签证书不应被系统 CA 信任");
        let message = error_chain(&error);
        assert!(
            message.contains("certificate") || message.contains("证书"),
            "错误信息应指出证书校验失败，实际：{message}"
        );
    }
}
