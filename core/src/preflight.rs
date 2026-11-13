//! 启动前置检查（preflight）。
//!
//! 在 master 拉起 listener、绑定端口之前跑一遍，任何一项失败都直接返回错误，
//! 由上层写日志并退出，避免进程带着坏配置继续跑。

use std::path::Path;

use thiserror::Error;
use tracing::info;

use red_cell_common::config::Profile;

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

    /// 配置里没有任何 HTTP listener，agent 无处回连。
    #[error("preflight: 未定义任何 listener，至少需要一个 Http listener 接收 agent 回连")]
    NoListeners,

    /// HTTPS listener 声明的证书文件不存在。
    #[error("preflight: listener '{listener}' 的 TLS 证书文件不存在: {path}")]
    TlsCertNotFound {
        /// 出问题的 listener 名称。
        listener: String,
        /// 缺失的证书路径。
        path: String,
    },

    /// HTTPS listener 声明的私钥文件不存在。
    #[error("preflight: listener '{listener}' 的 TLS 私钥文件不存在: {path}")]
    TlsKeyNotFound {
        /// 出问题的 listener 名称。
        listener: String,
        /// 缺失的私钥路径。
        path: String,
    },
}

/// 依次执行全部前置检查，全部通过后打印启动横幅。
pub fn run(
    profile: &Profile,
    master_key: &DbMasterKey,
    database_path: &Path,
) -> Result<(), PreflightError> {
    verify_master_key(master_key)?;
    let listener_count = verify_listeners(profile)?;
    verify_listener_tls_certs(profile)?;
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

/// 确认配置里至少有一个 HTTP listener。
fn verify_listeners(profile: &Profile) -> Result<usize, PreflightError> {
    let count = profile.listeners.http.len();
    if count == 0 {
        return Err(PreflightError::NoListeners);
    }
    info!(count, "listener 配置校验通过");
    Ok(count)
}

/// 逐个确认 HTTPS listener 的证书与私钥文件存在。
fn verify_listener_tls_certs(profile: &Profile) -> Result<(), PreflightError> {
    for listener in &profile.listeners.http {
        // 明文 HTTP listener 不需要证书，直接跳过。
        if !listener.secure {
            continue;
        }
        let Some(cert_config) = listener.cert.as_ref() else {
            continue;
        };

        if !Path::new(&cert_config.cert).is_file() {
            return Err(PreflightError::TlsCertNotFound {
                listener: listener.name.clone(),
                path: cert_config.cert.clone(),
            });
        }
        if !Path::new(&cert_config.key).is_file() {
            return Err(PreflightError::TlsKeyNotFound {
                listener: listener.name.clone(),
                path: cert_config.key.clone(),
            });
        }
        info!(listener = %listener.name, cert = %cert_config.cert, "listener TLS 证书校验通过");
    }
    Ok(())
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

    /// 构造一份最小可解析配置；`http_listener` 为真时追加一个明文 HTTP listener。
    fn profile_with_listener(http_listener: bool) -> Profile {
        let listener_block = if http_listener {
            r#"
Listeners {
  Http {
    Name = "test"
    Hosts = ["127.0.0.1"]
    HostBind = "0.0.0.0"
    HostRotation = "round-robin"
    PortBind = 8443
  }
}
"#
        } else {
            ""
        };
        let text = format!(
            r#"
Teamserver {{
  Host = "0.0.0.0"
  Port = 40056
}}
Demon {{}}
{listener_block}
"#
        );
        Profile::parse(&text).expect("最小配置应能解析")
    }

    #[test]
    fn master_key_roundtrip_passes() {
        let key = DbMasterKey::random().expect("rng");
        verify_master_key(&key).expect("主密钥自检应通过");
    }

    #[test]
    fn no_listener_is_rejected() {
        let profile = profile_with_listener(false);
        let err = verify_listeners(&profile).unwrap_err();
        assert!(matches!(err, PreflightError::NoListeners));
    }

    #[test]
    fn http_listener_is_accepted() {
        let profile = profile_with_listener(true);
        assert_eq!(verify_listeners(&profile).expect("应通过"), 1);
    }

    #[test]
    fn run_passes_with_valid_config() {
        let key = DbMasterKey::random().expect("rng");
        let profile = profile_with_listener(true);
        run(&profile, &key, Path::new("/tmp/test.sqlite")).expect("前置检查应通过");
    }
}
