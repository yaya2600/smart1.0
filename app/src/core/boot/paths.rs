//! 数据库文件路径推导与旧版主密钥文件的读取/退役。
//!
//! 历史：主密钥曾单独存为 `<db>.key`，用于把「拿到 .sqlite」与「拿到密钥」
//! 分成两件事。按用户要求，现在主密钥明文并入数据库 `ts_settings`
//! 的 `db.master_key`，旧 `.key` 文件只在新版本首次启动时迁移一次：
//! 内容一致就删除，不一致就改名留档并告警，绝不静默丢弃。
//!
//! 这里只做纯路径计算与文件读写，不碰数据库连接，方便单元测试直接覆盖。

use std::path::{Path, PathBuf};

use smartlink_core::database::DbMasterKey;
use tracing::{info, warn};

use super::BootError;

/// 由 profile 推导 SQLite 路径时使用的扩展名。
const DEFAULT_DATABASE_EXTENSION: &str = "sqlite";

/// 旧版主密钥文件的文件名后缀：与数据库同目录、同名前缀。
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

/// 由数据库路径推导旧版主密钥文件路径：同目录、同文件名前缀、追加 .key。
pub(super) fn master_key_path(database_path: &Path) -> PathBuf {
    let mut key_path = database_path.to_path_buf();
    let file_name = database_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    key_path.set_file_name(format!("{file_name}{MASTER_KEY_FILE_SUFFIX}"));
    key_path
}

/// 读取旧版 `<db>.key` 文件；文件不存在时返回 `None`。
///
/// 固定 32 字节、Unix 下权限 0600；长度或权限不对直接报错，避免把损坏的
/// 密钥当成有效值写进数据库。新版本不再创建这个文件。
pub(super) fn load_master_key_file(database_path: &Path) -> Result<Option<DbMasterKey>, BootError> {
    use std::fs;
    use std::io::Read;

    let key_path = master_key_path(database_path);
    let path_display = key_path.display().to_string();

    if !key_path.exists() {
        return Ok(None);
    }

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

    info!(path = %path_display, "发现旧版数据库主密钥文件，将并入数据库");
    Ok(Some(DbMasterKey::from_bytes(*raw)))
}

/// 把旧版 `<db>.key` 退役：内容与库里一致就删除，不一致就改名留档。
///
/// 返回值仅用于日志口径；文件不存在时什么也不做。
pub(super) fn retire_legacy_key_file(
    database_path: &Path,
    active_key: &DbMasterKey,
) -> Result<(), BootError> {
    use std::fs;

    let key_path = master_key_path(database_path);
    if !key_path.exists() {
        return Ok(());
    }
    let path_display = key_path.display().to_string();

    let raw = fs::read(&key_path).map_err(|error| BootError::MasterKey {
        path: path_display.clone(),
        message: format!("读取旧密钥文件失败: {error}"),
    })?;

    if raw.as_slice() == active_key.as_bytes().as_slice() {
        fs::remove_file(&key_path).map_err(|error| BootError::MasterKey {
            path: path_display.clone(),
            message: format!("删除旧密钥文件失败: {error}"),
        })?;
        info!(path = %path_display, "旧密钥文件已并入数据库并删除");
        return Ok(());
    }

    // 内容不一致：绝不删除，改名留档，让人工确认是否用错了数据库。
    let backup_path = key_path.with_extension("key.bak");
    fs::rename(&key_path, &backup_path).map_err(|error| BootError::MasterKey {
        path: path_display.clone(),
        message: format!("旧密钥与库内不一致，改名留档失败: {error}"),
    })?;
    warn!(
        path = %path_display,
        backup = %backup_path.display(),
        "旧密钥文件与数据库内主密钥不一致，已改名留档；agent 会话可能来自另一套密钥"
    );
    Ok(())
}
