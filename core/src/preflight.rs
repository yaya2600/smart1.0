//! 启动前置检查（preflight）。
//!
//! 只把「主密钥不可用」当成致命错误：密钥坏了数据库打不开，进程就该退出。
//! listener 的 TLS 证书缺失只在日志里告警——HTTPS listener 会在启动该条时
//! 失败并落库为 Error，用户在界面修正路径即可，不该拖垮整个进程。

use std::path::Path;

use thiserror::Error;
use tracing::{info, warn};

use red_cell_common::ListenerConfig;

use crate::DbMasterKey;
use crate::database::crypto::DbCryptoError;

/// 前置检查可能返回的错误。
#[derive(Debug, Error)]
pub enum PreflightError {
    /// 主密钥加密自检值失败：密钥本身不可用。
    #[error("preflight: 主密钥加密失败: {0}")]
    MasterKeyEncrypt(#[source] DbCryptoError),

    /// 主密钥解密自检值失败：密钥文件可能已损坏。
    #[error("preflight: 主密钥解密失败，密钥文件可能损坏: {0}")]
    MasterKeyDecrypt(#[source] DbCryptoError),

    /// 加解密往返后的明文与原文不一致。
    #[error("preflight: 主密钥往返校验明文不一致，密钥文件已损坏")]
    MasterKeyMismatch,
}

/// 依次执行全部前置检查，全部通过后打印启动横幅。
///
/// listener 配置来自数据库（v2 不再读 profile）：首次启动库为空时只告警，
/// 由用户在界面创建 listener；agent 回连前不会监听任何端口。
pub fn run(
    listeners: &[ListenerConfig],
    master_key: &DbMasterKey,
    database_path: &Path,
) -> Result<(), PreflightError> {
    verify_master_key(master_key)?;
    let listener_count = verify_listeners(listeners);
    verify_listener_tls_certs(listeners);
    log_startup_banner(listener_count, database_path);
    Ok(())
}

/// 加解密一段固定明文，验证主密钥可用。
fn verify_master_key(master_key: &DbMasterKey) -> Result<(), PreflightError> {
    // 自检明文只用于往返比对，不含任何业务数据。
    const PROBE: &[u8] = b"preflight-roundtrip-check";

    let encrypted = master_key.encrypt(PROBE).map_err(PreflightError::MasterKeyEncrypt)?;
    let decrypted = master_key.decrypt(&encrypted).map_err(PreflightError::MasterKeyDecrypt)?;
    if decrypted.as_slice() != PROBE {
        return Err(PreflightError::MasterKeyMismatch);
    }
    info!("主密钥加解密往返校验通过");
    Ok(())
}

/// 统计已持久化的 HTTP listener；零条只告警，不阻断启动。
fn verify_listeners(listeners: &[ListenerConfig]) -> usize {
    let count = listeners.len();
    if count == 0 {
        // v2 首次启动库里必然没有 listener，此时中止会让用户无法进入界面创建。
        warn!("数据库中没有 listener 配置，启动后请在界面创建；创建前不会监听任何端口");
    } else {
        info!(count, "listener 配置校验通过");
    }
    count
}

/// 逐个检查 HTTPS listener 的证书与私钥文件；缺失只告警，不阻断启动。
fn verify_listener_tls_certs(listeners: &[ListenerConfig]) {
    for listener in listeners {
        let ListenerConfig::Http(config) = listener;
        // 明文 HTTP listener 不需要证书，直接跳过。
        if !config.secure {
            continue;
        }
        let Some(cert_config) = config.cert.as_ref() else {
            continue;
        };

        if !Path::new(&cert_config.cert).is_file() {
            warn!(
                listener = %config.name,
                path = %cert_config.cert,
                "HTTPS listener 的 TLS 证书文件缺失，该 listener 启动时会失败；请在界面修正或删除"
            );
            continue;
        }
        if !Path::new(&cert_config.key).is_file() {
            warn!(
                listener = %config.name,
                path = %cert_config.key,
                "HTTPS listener 的 TLS 私钥文件缺失，该 listener 启动时会失败；请在界面修正或删除"
            );
            continue;
        }
        info!(listener = %config.name, cert = %cert_config.cert, "listener TLS 证书校验通过");
    }
}

/// 打印一次性启动横幅，方便事后从日志复盘本次运行配置。
fn log_startup_banner(listener_count: usize, database_path: &Path) {
    info!(
        version = env!("CARGO_PKG_VERSION"),
        listeners = listener_count,
        database = %database_path.display(),
        "SmartLink 启动（单机单用户模式）"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 明文 HTTP listener 的最小 JSON；字段名与 serde 的 snake_case 映射一致。
    const PLAIN_HTTP_JSON: &str = r#"{
        "protocol": "http",
        "config": {
            "name": "test",
            "hosts": ["127.0.0.1"],
            "host_bind": "0.0.0.0",
            "host_rotation": "round-robin",
            "port_bind": 8443
        }
    }"#;

    fn parse_listener(text: &str) -> ListenerConfig {
        serde_json::from_str(text).expect("listener JSON 应能解析")
    }

    fn plain_listener() -> ListenerConfig {
        parse_listener(PLAIN_HTTP_JSON)
    }

    #[test]
    fn master_key_roundtrip_passes() {
        let key = DbMasterKey::random().expect("rng");
        verify_master_key(&key).expect("主密钥自检应通过");
    }

    #[test]
    fn empty_listener_list_only_warns() {
        assert_eq!(verify_listeners(&[]), 0, "零 listener 应返回 0 而不是报错");
    }

    #[test]
    fn http_listener_is_counted() {
        assert_eq!(verify_listeners(&[plain_listener()]), 1);
    }

    #[test]
    fn missing_tls_cert_only_warns() {
        let missing = std::env::temp_dir().join("definitely-missing-preflight-cert.pem");
        let listener: ListenerConfig = serde_json::from_value(serde_json::json!({
            "protocol": "http",
            "config": {
                "name": "secure-test",
                "hosts": ["127.0.0.1"],
                "host_bind": "0.0.0.0",
                "host_rotation": "round-robin",
                "port_bind": 8443,
                "secure": true,
                "cert": {
                    "cert": missing.to_string_lossy(),
                    "key": missing.to_string_lossy()
                }
            }
        }))
        .expect("secure listener JSON 应能解析");

        verify_listener_tls_certs(&[listener]);
    }

    #[test]
    fn run_passes_with_valid_config() {
        let key = DbMasterKey::random().expect("rng");
        run(&[plain_listener()], &key, Path::new("test.sqlite")).expect("前置检查应通过");
    }
}
