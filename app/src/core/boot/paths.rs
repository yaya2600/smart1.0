//! 数据库文件路径推导与主密钥文件的读取/生成。
//!
//! 密钥文件必须与 SQLite 文件分离：单独泄露 `.sqlite` 不足以解密 agent 会话密钥。
//! 这里只做纯路径计算与文件读写，不碰数据库连接，方便单元测试直接覆盖。

use std::path::{Path, PathBuf};

use smartlink_core::database::DbMasterKey;
use tracing::info;

use super::BootError;

/// 由 profile 推导 SQLite 路径时使用的扩展名。
const DEFAULT_DATABASE_EXTENSION: &str = "sqlite";

/// 数据库主密钥文件的文件名后缀：与数据库同目录、同名前缀。
const MASTER_KEY_FILE_SUFFIX: &str = ".key";

/// 主密钥文件的固定长度（字节）。
///
/// AES-256 需要 32 字节密钥；长度不匹配即视为文件损坏或被篡改。
const MASTER_KEY_FILE_LEN: usize = 32;

/// Unix 主密钥文件的目标权限：仅所有者可读写。
#[cfg(unix)]
const MASTER_KEY_FILE_MODE: u32 = 0o600;

/// 解析数据库文件路径：显式配置优先，否则把 profile 路径的扩展名换成 sqlite。
pub(super) fn resolve_database_path(profile: &Path, configured: Option<&PathBuf>) -> PathBuf {
    configured.cloned().unwrap_or_else(|| {
        let mut path = profile.to_path_buf();
        path.set_extension(DEFAULT_DATABASE_EXTENSION);
        path
    })
}

/// 由数据库路径推导主密钥文件路径：同目录、同文件名前缀、追加 .key。
pub(super) fn master_key_path(database_path: &Path) -> PathBuf {
    let mut key_path = database_path.to_path_buf();
    let file_name = database_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    key_path.set_file_name(format!("{file_name}{MASTER_KEY_FILE_SUFFIX}"));
    key_path
}

/// 读取主密钥；文件不存在时生成一把新密钥并落盘。
///
/// 密钥文件固定 32 字节、Unix 下权限 0600，且必须与 SQLite 文件分离：
/// 单独泄露 .sqlite 不足以解密 agent 会话密钥。
pub(super) fn load_or_create_master_key(database_path: &Path) -> Result<DbMasterKey, BootError> {
    use std::fs;
    use std::io::{Read, Write};

    let key_path = master_key_path(database_path);
    let path_display = key_path.display().to_string();

    if key_path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = fs::metadata(&key_path).map_err(|error| BootError::MasterKey {
                path: path_display.clone(),
                message: format!("无法读取密钥文件属性: {error}"),
            })?;
            let mode = metadata.permissions().mode() & 0o777;
            if mode != MASTER_KEY_FILE_MODE {
                return Err(BootError::MasterKey {
                    path: path_display.clone(),
                    message: format!(
                        "文件权限为 {mode:#05o}，要求 0600；请执行: chmod 600 {path_display}"
                    ),
                });
            }
        }

        let mut file = fs::File::open(&key_path).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法打开密钥文件: {error}"),
        })?;
        let mut raw = zeroize::Zeroizing::new([0u8; MASTER_KEY_FILE_LEN]);
        file.read_exact(raw.as_mut()).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("密钥文件必须恰好 {MASTER_KEY_FILE_LEN} 字节，可能已损坏: {error}"),
        })?;

        // 多读 1 字节：能读出内容说明文件比约定更长，视为损坏或被篡改。
        let mut extra = [0u8; 1];
        if file.read(&mut extra).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("读取密钥文件尾部失败: {error}"),
        })? != 0
        {
            return Err(BootError::MasterKey {
                path: path_display.clone(),
                message: "密钥文件超过 32 字节，可能已损坏或被篡改".to_owned(),
            });
        }

        info!(path = %path_display, "已从密钥文件加载数据库主密钥");
        Ok(DbMasterKey::from_bytes(*raw))
    } else {
        let key = DbMasterKey::random().map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法生成数据库主密钥（OS RNG 不可用）: {error}"),
        })?;

        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(MASTER_KEY_FILE_MODE)
                .open(&key_path)
                .map_err(|error| BootError::MasterKey {
                    path: path_display.clone(),
                    message: format!("无法创建密钥文件: {error}"),
                })?
        };
        #[cfg(not(unix))]
        let mut file = fs::File::create_new(&key_path).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法创建密钥文件: {error}"),
        })?;

        file.write_all(key.as_bytes()).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("无法写入密钥文件: {error}"),
        })?;
        info!(path = %path_display, "已生成新的数据库主密钥——请妥善保管该文件");
        Ok(key)
    }
}
