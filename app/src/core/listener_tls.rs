//! HTTPS 监听器持久化自签证书自动签发与生命周期辅助。
//!
//! 为什么要在 `app` 层把留空的 HTTPS 证书落盘并写回 `config.cert`：
//! - 仅在传输层（`edge`）生成内存临时自签证书时，重启后指纹就会变化，而且
//!   `payload_builder` 读不到磁盘证书路径，导致编译出来的 Specter / Phantom
//!   缺少 `PINNED_CERT_PEM`，运行时用公共根 CA 校验必然 TLS 握手失败；
//! - 落盘到 `<data_dir>/certs/<stem>.{crt,key}` 并回写配置后，重启不丢指纹、
//!   载荷构建自动固定信任、用户也仍可随时在界面替换为正式 CA 证书。

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use red_cell_common::config::HttpListenerCertConfig;
use red_cell_common::tls::{
    TlsKeyAlgorithm, inspect_tls_cert_pem, load_tls_identity_from_files,
    resolve_or_persist_tls_identity, validate_tls_not_expired,
};
use red_cell_common::{HttpListenerConfig, ListenerConfig, ListenerTlsConfig};
use serde::Serialize;
use smartlink_core::ai::types::ToolError;
use tracing::{info, warn};

/// 证书来源类型：系统自动托管或自签证书。
const TLS_SOURCE_SELF_SIGNED: &str = "self_signed";

/// 证书来源类型：用户指定的正式 CA 或外部自定义证书。
const TLS_SOURCE_CUSTOM: &str = "custom";

/// 监听器列表与详情附带的 TLS 证书元信息摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ListenerTlsCertSummary {
    /// 证书来源：`self_signed`（自动/自签）或 `custom`（用户自定义/正式 CA）。
    pub source: &'static str,
    /// 证书文件路径（若有）。
    pub cert_path: Option<String>,
    /// 主题 DN（例如 `CN=127.0.0.1`）。
    pub subject: String,
    /// 签发者 DN。
    pub issuer: String,
    /// 是否自签（主题与签发者 DN 一致）。
    pub self_signed: bool,
    /// 生效起始时间（RFC 3339 UTC）。
    pub not_before: String,
    /// 过期截止时间（RFC 3339 UTC）。
    pub not_after: String,
    /// 距离过期的剩余天数；`<= 0` 表示已过期。
    pub days_remaining: i64,
    /// 叶子证书 DER 的 SHA-256 指纹（大写冒号分隔）。
    pub sha256_fingerprint: String,
    /// Subject Alternative Name 列表。
    pub sans: Vec<String>,
}

/// 自动生成证书在数据目录下的子目录名。
const LISTENER_CERTS_SUBDIR: &str = "certs";

/// 证书文件名主干的最大 ASCII 字符数，避免 Windows 路径过长。
const MAX_CERT_STEM_LEN: usize = 48;

/// FNV-1a 64 位偏移基值（用于规避清洗后文件名碰撞，不涉及密码学）。
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a 64 位质数乘子。
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

/// 证书自动签发失败的稳定错误码。
const TLS_CERT_ERROR_CODE: &str = "LISTENER_TLS_CERT_ERROR";

/// 计算监听器证书目录路径（尽量规范为绝对路径，避免子进程切换工作目录时找不到文件）。
pub(crate) fn listener_certs_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join(LISTENER_CERTS_SUBDIR);
    std::path::absolute(&dir).unwrap_or(dir)
}

/// 将监听器名清洗为安全且无碰撞的文件名主干。
///
/// 常见 ASCII 名称（如 `https-443`）直接保留原样；若包含路径分隔符、空白或非 ASCII
/// 字符（如中文名），则附带原始名称的 8 位十六进制摘要，确保不同监听器绝不复用同一份证书。
pub(crate) fn cert_file_stem(listener_name: &str) -> String {
    let mut sanitized = String::with_capacity(listener_name.len().min(MAX_CERT_STEM_LEN));
    let mut modified = false;

    for ch in listener_name.chars() {
        if sanitized.len() >= MAX_CERT_STEM_LEN {
            modified = true;
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            sanitized.push(ch);
        } else {
            modified = true;
            if !sanitized.ends_with('_') {
                sanitized.push('_');
            }
        }
    }

    let trimmed = sanitized.trim_matches('_');
    if !modified && !trimmed.is_empty() {
        return trimmed.to_owned();
    }

    let digest = fnv1a_64(listener_name.as_bytes());
    let short_hash = format!("{:08x}", digest as u32);
    if trimmed.is_empty() {
        format!("listener-{short_hash}")
    } else {
        format!("{trimmed}-{short_hash}")
    }
}

/// 64 位 FNV-1a 哈希：纯确定性文件名消歧，不依赖额外加密 crate。
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV1A_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

/// 推导指定监听器在自动托管目录中的 `(cert_path, key_path)`。
pub(crate) fn managed_cert_paths(data_dir: &Path, listener_name: &str) -> (PathBuf, PathBuf) {
    let dir = listener_certs_dir(data_dir);
    let stem = cert_file_stem(listener_name);
    (dir.join(format!("{stem}.crt")), dir.join(format!("{stem}.key")))
}

/// 从 HTTP 监听器配置提取自签证书 SAN 列表（去重，保序）。
///
/// 收集全部回连主机（`hosts`）、非通配绑定地址与 `host_header`；当绑定地址是
/// `0.0.0.0` / `::` 或列表为空时自动补齐 `127.0.0.1` 与 `localhost`，便于本机联调。
pub(crate) fn subject_alt_names_for_http(config: &HttpListenerConfig) -> Vec<String> {
    let mut names = Vec::new();
    let mut add_local_fallbacks = false;

    for raw in config
        .hosts
        .iter()
        .chain(std::iter::once(&config.host_bind))
        .chain(config.host_header.iter())
    {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.parse::<IpAddr>().is_ok_and(|addr| addr.is_unspecified()) {
            add_local_fallbacks = true;
            continue;
        }
        if !names.iter().any(|entry| entry == trimmed) {
            names.push(trimmed.to_owned());
        }
    }

    if add_local_fallbacks || names.is_empty() {
        for fallback in ["127.0.0.1", "localhost"] {
            if !names.iter().any(|entry| entry == fallback) {
                names.push(fallback.to_owned());
            }
        }
    }

    names
}

/// 确保 HTTPS 监听器具备可用的持久化证书路径。
///
/// 返回 `Ok(true)` 表示本函数为该监听器自动补齐或重新生成了持久化自签证书并写入
/// `config.cert`；返回 `Ok(false)` 表示无需改动（明文 HTTP 或已有显式有效证书）。
///
/// 触发规则：
/// - `secure == false`：明文 HTTP，跳过；
/// - `cert.is_some()`：用户已填自定义路径（或已有持久化证书），尊重原值不覆盖；
/// - `cert.is_none()`：在 `<data_dir>/certs/` 下复用未过期的托管证书或现签 ECDSA P-256
///   自签证书落盘，并将绝对路径写回 `config.cert`。当 `force_regenerate == true` 时
///   先删旧托管文件再按最新 SAN 重签（例如用户在编辑弹窗里修改回连主机并清空证书路径）。
pub(crate) fn ensure_https_listener_cert(
    data_dir: &Path,
    config: &mut ListenerConfig,
    force_regenerate: bool,
) -> Result<bool, ToolError> {
    let ListenerConfig::Http(http) = config;
    if !http.secure {
        return Ok(false);
    }

    let certs_dir = listener_certs_dir(data_dir);

    // 已有显式证书路径时：
    // - 位于用户自定义目录（不在托管 certs/ 内）一律尊重不碰；
    // - 位于本程序托管 certs/ 内且文件完好未过期，直接复用；若被误删或过期则原地补签。
    if let Some(existing) = http.cert.as_ref() {
        let cert_abs = std::path::absolute(Path::new(&existing.cert))
            .unwrap_or_else(|_| PathBuf::from(&existing.cert));
        let key_abs = std::path::absolute(Path::new(&existing.key))
            .unwrap_or_else(|_| PathBuf::from(&existing.key));
        let is_managed = cert_abs.starts_with(&certs_dir) && key_abs.starts_with(&certs_dir);
        if !is_managed {
            return Ok(false);
        }
        let still_valid = cert_abs.is_file()
            && key_abs.is_file()
            && load_tls_identity_from_files(&cert_abs, &key_abs)
                .and_then(|identity| validate_tls_not_expired(identity.certificate_pem()))
                .is_ok();
        if still_valid {
            return Ok(false);
        }
        warn!(
            listener = %http.name,
            cert = %cert_abs.display(),
            "托管 HTTPS 证书文件缺失或已过期，将自动重新签发"
        );
    }

    std::fs::create_dir_all(&certs_dir).map_err(|error| {
        ToolError::api(
            TLS_CERT_ERROR_CODE,
            format!("创建证书目录 {} 失败：{error}", certs_dir.display()),
        )
    })?;

    let (cert_path, key_path) = managed_cert_paths(data_dir, &http.name);

    // 判断磁盘上已有托管证书是否可复用；强制重签或已过期/损坏则清理后重新签发。
    let mut should_remove_stale = force_regenerate;
    if !should_remove_stale && cert_path.is_file() && key_path.is_file() {
        let reusable = load_tls_identity_from_files(&cert_path, &key_path)
            .and_then(|identity| validate_tls_not_expired(identity.certificate_pem()));
        if let Err(error) = reusable {
            warn!(
                listener = %http.name,
                cert = %cert_path.display(),
                error = %error,
                "已有托管 HTTPS 证书已过期或损坏，将自动重新签发"
            );
            should_remove_stale = true;
        }
    }

    if should_remove_stale {
        remove_if_exists(&cert_path);
        remove_if_exists(&key_path);
    }

    let sans = subject_alt_names_for_http(http);
    let cert_config: Option<&HttpListenerCertConfig> = None;
    resolve_or_persist_tls_identity(
        &sans,
        cert_config,
        &cert_path,
        &key_path,
        TlsKeyAlgorithm::EcdsaP256,
    )
    .map_err(|error| {
        ToolError::api(
            TLS_CERT_ERROR_CODE,
            format!("为 HTTPS 监听器 `{}` 自动生成自签证书失败：{error}", http.name),
        )
    })?;

    let cert_str = cert_path.display().to_string();
    let key_str = key_path.display().to_string();
    info!(
        listener = %http.name,
        cert = %cert_str,
        key = %key_str,
        sans = ?sans,
        regenerated = should_remove_stale,
        "HTTPS 监听器已就绪持久化自签证书（Specter / Phantom 构建将自动固定信任）"
    );

    http.cert = Some(ListenerTlsConfig { cert: cert_str, key: key_str });
    Ok(true)
}

/// 解析 HTTPS 监听器的当前磁盘证书元信息；明文 HTTP、未落盘或解析失败时返回 `None`。
pub(crate) fn inspect_listener_tls_cert(
    data_dir: &Path,
    config: &ListenerConfig,
) -> Option<ListenerTlsCertSummary> {
    let ListenerConfig::Http(http) = config;
    if !http.secure {
        return None;
    }
    let tls = http.cert.as_ref()?;
    let cert_path = Path::new(&tls.cert);
    let cert_pem = match std::fs::read(cert_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            warn!(
                listener = %http.name,
                path = %cert_path.display(),
                error = %error,
                "读取监听器 TLS 证书文件失败，跳过证书摘要"
            );
            return None;
        }
    };
    let info = match inspect_tls_cert_pem(&cert_pem) {
        Ok(info) => info,
        Err(error) => {
            warn!(
                listener = %http.name,
                path = %cert_path.display(),
                error = %error,
                "解析监听器 TLS 证书失败，跳过证书摘要"
            );
            return None;
        }
    };

    let certs_dir = listener_certs_dir(data_dir);
    let cert_abs = std::path::absolute(cert_path).unwrap_or_else(|_| cert_path.to_path_buf());
    let is_managed = cert_abs.starts_with(&certs_dir);
    let source =
        if is_managed || info.self_signed { TLS_SOURCE_SELF_SIGNED } else { TLS_SOURCE_CUSTOM };

    Some(ListenerTlsCertSummary {
        source,
        cert_path: Some(tls.cert.clone()),
        subject: info.subject,
        issuer: info.issuer,
        self_signed: info.self_signed,
        not_before: info.not_before,
        not_after: info.not_after,
        days_remaining: info.days_remaining,
        sha256_fingerprint: info.sha256_fingerprint,
        sans: info.sans,
    })
}

/// 读取 HTTPS 监听器的 PEM 证书全文，供前端一键导出证书文件。
pub(crate) fn read_listener_tls_cert_pem(
    config: &ListenerConfig,
) -> Result<(String, String), ToolError> {
    let ListenerConfig::Http(http) = config;
    if !http.secure {
        return Err(ToolError::invalid(format!(
            "监听器 `{}` 为明文 HTTP，没有 TLS 证书",
            http.name
        )));
    }
    let Some(tls) = http.cert.as_ref() else {
        return Err(ToolError::api(
            TLS_CERT_ERROR_CODE,
            format!("监听器 `{}` 尚未落盘持久化 TLS 证书，请先启动或重新保存配置", http.name),
        ));
    };
    let cert_pem = std::fs::read_to_string(&tls.cert).map_err(|error| {
        ToolError::api(
            TLS_CERT_ERROR_CODE,
            format!("读取监听器 `{}` 证书文件 {} 失败：{error}", http.name, tls.cert),
        )
    })?;
    let filename = format!("{}.crt", cert_file_stem(&http.name));
    Ok((cert_pem, filename))
}

/// 删除监听器时顺手清理本程序托管在 `<data_dir>/certs/` 下的自动生成证书。
///
/// 绝不触碰用户自行指定在其它目录的正式 CA 证书文件。
pub(crate) fn cleanup_managed_cert_files(data_dir: &Path, config: &ListenerConfig) {
    let ListenerConfig::Http(http) = config;
    let Some(tls) = http.cert.as_ref() else {
        return;
    };
    let certs_dir = listener_certs_dir(data_dir);
    for raw_path in [&tls.cert, &tls.key] {
        let candidate = Path::new(raw_path);
        let abs = std::path::absolute(candidate).unwrap_or_else(|_| candidate.to_path_buf());
        if abs.starts_with(&certs_dir) {
            remove_if_exists(&abs);
        }
    }
}

/// 删除单个文件（不存在时静默忽略，其它错误只打告警不阻断主流程）。
fn remove_if_exists(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            warn!(path = %path.display(), error = %error, "清理托管 TLS 证书文件失败");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_https_config(name: &str, hosts: Vec<&str>) -> ListenerConfig {
        ListenerConfig::Http(Box::new(HttpListenerConfig {
            name: name.to_owned(),
            kill_date: None,
            working_hours: None,
            hosts: hosts.into_iter().map(str::to_owned).collect(),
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
            suppress_opsec_warnings: false,
        }))
    }

    #[test]
    fn cert_file_stem_preserves_safe_ascii_and_disambiguates_special_names() {
        assert_eq!(cert_file_stem("https-443"), "https-443");
        assert_eq!(cert_file_stem("edge_prod_01"), "edge_prod_01");

        let a = cert_file_stem("测试/1");
        let b = cert_file_stem("测试/2");
        assert_ne!(a, b);
        assert!(!a.contains('/'));
        assert!(!a.contains('\\'));
    }

    #[test]
    fn ensure_https_listener_cert_persists_reuses_and_regenerates() {
        let dir = std::env::temp_dir()
            .join(format!("smartlink-listener-tls-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // 1. 首次调用：自动落盘并写回 config.cert。
        let mut cfg = sample_https_config("https-main", vec!["192.168.10.20"]);
        let changed = ensure_https_listener_cert(&dir, &mut cfg, false).unwrap();
        assert!(changed);
        let ListenerConfig::Http(http) = &cfg;
        let tls = http.cert.as_ref().expect("应自动回填持久化证书路径");
        let first_pem = std::fs::read(&tls.cert).expect("证书文件应落盘");
        let first_key = std::fs::read(&tls.key).expect("私钥文件应落盘");
        assert!(!first_pem.is_empty());
        assert!(!first_key.is_empty());

        // 2. 再次调用（未强制重签）：应直接复用磁盘上的同一份证书（指纹不变）。
        let mut cfg2 = sample_https_config("https-main", vec!["192.168.10.20"]);
        assert!(ensure_https_listener_cert(&dir, &mut cfg2, false).unwrap());
        assert_eq!(std::fs::read(&tls.cert).unwrap(), first_pem);

        // 3. 强制重签：应覆盖生成新证书。
        let mut cfg3 = sample_https_config("https-main", vec!["10.0.0.8"]);
        assert!(ensure_https_listener_cert(&dir, &mut cfg3, true).unwrap());
        assert_ne!(std::fs::read(&tls.cert).unwrap(), first_pem);

        // 4. 删除清理：只删托管目录里的文件。
        cleanup_managed_cert_files(&dir, &cfg3);
        assert!(!Path::new(&tls.cert).exists());
        assert!(!Path::new(&tls.key).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_skips_plain_http_and_explicit_custom_cert() {
        let dir = std::env::temp_dir()
            .join(format!("smartlink-listener-tls-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // 明文 HTTP 不生成证书。
        let mut http_cfg = sample_https_config("plain-8080", vec!["127.0.0.1"]);
        let ListenerConfig::Http(inner) = &mut http_cfg;
        inner.secure = false;
        assert!(!ensure_https_listener_cert(&dir, &mut http_cfg, false).unwrap());
        let ListenerConfig::Http(inner) = &http_cfg;
        assert!(inner.cert.is_none());

        // 已有自定义路径的 HTTPS 不覆盖。
        let mut custom = sample_https_config("custom-https", vec!["example.com"]);
        let ListenerConfig::Http(inner) = &mut custom;
        inner.cert = Some(ListenerTlsConfig {
            cert: "/custom/fullchain.pem".to_owned(),
            key: "/custom/privkey.pem".to_owned(),
        });
        assert!(!ensure_https_listener_cert(&dir, &mut custom, true).unwrap());
        let ListenerConfig::Http(inner) = &custom;
        assert_eq!(inner.cert.as_ref().unwrap().cert, "/custom/fullchain.pem");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_and_export_self_signed_cert_metadata() {
        let dir = std::env::temp_dir()
            .join(format!("smartlink-listener-tls-inspect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let mut cfg = sample_https_config("https-inspect", vec!["127.0.0.1", "c2.local"]);
        assert!(ensure_https_listener_cert(&dir, &mut cfg, false).unwrap());

        let summary = inspect_listener_tls_cert(&dir, &cfg).expect("应解析出自签证书元信息");
        assert_eq!(summary.source, TLS_SOURCE_SELF_SIGNED);
        assert!(summary.self_signed);
        assert!(summary.days_remaining > 0);
        // SHA-256 为 32 字节 = 32*2 + 31 个冒号 = 95 字符。
        assert_eq!(summary.sha256_fingerprint.len(), 95);
        assert!(summary.sans.iter().any(|s| s == "127.0.0.1"));
        assert!(summary.sans.iter().any(|s| s == "c2.local"));

        let (pem, filename) = read_listener_tls_cert_pem(&cfg).expect("应能读取 PEM 证书");
        assert_eq!(filename, "https-inspect.crt");
        assert!(pem.contains("BEGIN CERTIFICATE"));

        cleanup_managed_cert_files(&dir, &cfg);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
