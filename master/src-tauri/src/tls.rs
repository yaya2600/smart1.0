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

/// 证书探测的读/写超时，单位秒。
///
/// 链路被中间设备重置时 `read` 可能一直等到系统默认超时（数十秒），
/// 设置页不能为此卡住，因此探测单独限制在 5 秒。
const CERT_PROBE_TIMEOUT_SECS: u64 = 5;

/// 把 64 位小写十六进制指纹转成 openssl 展示格式（大写、冒号分隔）。
///
/// 设置页要求用户肉眼比对指纹，冒号分隔更易读；Rust 侧比较前仍会归一化，
/// 因此两种格式都能用。
pub(crate) fn format_fingerprint_colon(hex: &str) -> String {
    hex.as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

/// 从 `http(s)://host[:port]` 中取出主机与端口，供证书探测使用。
///
/// 只接受带显式端口的地址：teamserver 默认不用 443，缺端口时探测会连错地方。
fn split_host_port(base_url: &str) -> Result<(String, u16), String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| format!("地址必须以 http:// 或 https:// 开头：{base_url}"))?;
    // 去掉可能存在的路径部分（例如 https://host:50000/api/v1）。
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    if authority.is_empty() {
        return Err(format!("地址缺少主机名：{base_url}"));
    }
    // 必须用 rsplit_once：IPv6 字面量里含有多个冒号。
    let Some((host, port)) = authority.rsplit_once(':') else {
        return Err(format!(
            "地址缺少端口：{base_url}（teamserver 需要显式端口，例如 https://127.0.0.1:50000）"
        ));
    };
    // IPv6 字面量在 URL 中带方括号，rustls 的 ServerName 不接受方括号。
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return Err(format!("地址缺少主机名：{base_url}"));
    }
    let port =
        port.parse::<u16>().map_err(|error| format!("端口不是合法数字：{port}（{error}）"))?;
    Ok((host.to_string(), port))
}

/// 探测目标 teamserver 的证书，返回叶子证书的 SHA-256 指纹（冒号分隔）。
///
/// 这里刻意不校验证书链：目的就是「首次连接自签 teamserver 时取得可以
/// 固定下来的指纹」。返回值只供用户确认后写入配置，不参与任何自动信任
/// 决策；抓取到证书后立即终止握手，不会把未校验的连接用于业务请求。
pub async fn fetch_server_fingerprint(base_url: &str) -> Result<String, String> {
    let target = base_url.to_string();
    tokio::task::spawn_blocking(move || fetch_server_fingerprint_blocking(&target))
        .await
        .map_err(|error| format!("证书探测任务异常结束：{error}"))?
}

/// 同步实现：在独立线程里完成一次「连 TCP + 收 Certificate」的 TLS 握手。
fn fetch_server_fingerprint_blocking(base_url: &str) -> Result<String, String> {
    use std::sync::Mutex;
    use std::time::Duration as StdDuration;

    let (host, port) = split_host_port(base_url)?;
    // 抓取到的叶子证书 DER；校验器在握手回调里写入。
    let captured: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let provider = rustls::crypto::ring::default_provider();
    let verifier = Arc::new(CaptureCertVerifier {
        captured: Arc::clone(&captured),
        provider: provider.clone(),
    });
    let builder = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("初始化 TLS 协议版本失败：{error}"))?;
    let mut config =
        builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];

    let server_name = ServerName::try_from(host.clone())
        .map_err(|error| format!("主机名不能用于 TLS：{host}（{error}）"))?;
    let connection = rustls::ClientConnection::new(Arc::new(config), server_name)
        .map_err(|error| format!("创建 TLS 连接失败：{error}"))?;
    let socket = std::net::TcpStream::connect((host.as_str(), port))
        .map_err(|error| format!("连接 {host}:{port} 失败：{error}"))?;
    socket
        .set_read_timeout(Some(StdDuration::from_secs(CERT_PROBE_TIMEOUT_SECS)))
        .map_err(|error| format!("设置读超时失败：{error}"))?;
    socket
        .set_write_timeout(Some(StdDuration::from_secs(CERT_PROBE_TIMEOUT_SECS)))
        .map_err(|error| format!("设置写超时失败：{error}"))?;

    let mut stream = rustls::StreamOwned::new(connection, socket);
    // 抓取型校验器收到 Certificate 后即返回错误终止握手，这里必然得到 Err；
    // 只要 captured 有值就说明探测成功，握手错误本身不需要上抛。
    let _ = stream.conn.complete_io(&mut stream.sock);
    drop(stream);

    let cert = captured
        .lock()
        .map_err(|error| format!("读取探测结果失败：{error}"))?
        .clone()
        .ok_or_else(|| {
            format!(
                "未能从 {host}:{port} 取得证书：请确认地址与端口；若域名握手被重置，请改用 IP 地址"
            )
        })?;
    Ok(format_fingerprint_colon(&certificate_fingerprint(&cert)))
}

/// 只负责抓取叶子证书、不做信任判定的校验器。
#[derive(Debug)]
struct CaptureCertVerifier {
    /// 抓到的叶子证书 DER，握手回调写入。
    captured: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    /// 握手签名校验使用的密码学后端。
    provider: rustls::crypto::CryptoProvider,
}

impl ServerCertVerifier for CaptureCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut slot) = self.captured.lock() {
            *slot = Some(end_entity.as_ref().to_vec());
        }
        // 抓到即终止：探测只需要证书本体，不继续建立未校验的可用连接。
        Err(rustls::Error::General("certificate captured".to_string()))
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

    /// 真机验证：读取自签 teamserver 的叶子证书指纹。
    ///
    /// 默认忽略，避免离线环境访问外网；手动运行：
    /// `MASTER_TLS_PROBE_URL=https://host:50000 cargo test -p master --lib probes_real -- --ignored`
    #[tokio::test]
    #[ignore = "需要真实 teamserver，设置 MASTER_TLS_PROBE_URL 后运行"]
    async fn probes_real_teamserver_fingerprint() {
        let url = std::env::var("MASTER_TLS_PROBE_URL").expect("必须设置 MASTER_TLS_PROBE_URL");
        let fingerprint = fetch_server_fingerprint(&url).await.expect("应能读到叶子证书");
        assert_eq!(fingerprint.len(), 95, "冒号分隔的 SHA-256 指纹应有 95 个字符");
        assert!(normalize_fingerprint(&fingerprint).is_ok(), "返回值必须能被归一化");
    }

    #[test]
    fn formats_fingerprint_as_openssl_style() {
        let plain = "c7f78cd422714bca87701c3397746f8cc48af74e0e46dcefb0d5aad38c8ab181";
        let formatted = format_fingerprint_colon(plain);
        assert!(formatted.starts_with("C7:F7:8C:D4"));
        assert!(formatted.ends_with("8A:B1:81"));
        // 展示格式必须能被归一化函数还原，否则用户复制回去会校验失败。
        assert_eq!(normalize_fingerprint(&formatted).expect("展示格式应可解析"), plain);
    }

    #[test]
    fn splits_host_and_port_from_base_url() {
        assert_eq!(
            split_host_port("https://47.109.103.59:50000").expect("IP 直连地址"),
            ("47.109.103.59".to_string(), 50000)
        );
        assert_eq!(
            split_host_port(" http://127.0.0.1:50000/api/v1/ ").expect("带路径与空白的地址"),
            ("127.0.0.1".to_string(), 50000)
        );
        assert_eq!(
            split_host_port("https://[::1]:50000").expect("IPv6 字面量"),
            ("::1".to_string(), 50000)
        );
    }

    #[test]
    fn rejects_base_url_without_port_or_scheme() {
        assert!(split_host_port("https://teamserver.example").is_err());
        assert!(split_host_port("teamserver.example:50000").is_err());
        assert!(split_host_port("https://:50000").is_err());
    }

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
