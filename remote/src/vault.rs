//! 远程凭据保险箱（M1）：密码 / 私钥的落库加密。
//!
//! 表里只存 `base64(nonce12 || AES-256-GCM 密文 || tag16)`，密钥优先复用
//! `ts_settings.db.master_key`（与 agent 会话密钥同一把，启动时必定存在）。
//! `Core` 构造是同步的，所以密钥必须惰性解析：第一次读写凭据时才去查设置表，
//! 之后用进程内缓存，避免每次连接都读一次库。
//!
//! 安全口径：明文只以 [`Zeroizing<String>`] 交给调用方，日志只允许出现
//! `credential_ref` 的前缀与长度，任何分支都不打印 `secret`。

use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

use smartlink_database::{DbMasterKey, SettingsRepository, TeamserverError};

/// 兜底密钥在 `ts_settings` 里的键名。
///
/// 正常启动路径已经有 `db.master_key`；只有测试装配或老库缺键时才会走到这里。
const FALLBACK_KEY_SETTING: &str = "remote.vault_key";

/// `credential_ref` 的随机字节数：16 字节 → 32 位小写十六进制。
///
/// 128 位随机量在单机单用户场景下碰撞概率可以忽略，同时又足够短，
/// 适合直接进索引与日志前缀。
const REF_RANDOM_BYTES: usize = 16;

/// 日志里允许展示的引用前缀字符数。
const REF_LOG_PREFIX_CHARS: usize = 8;

/// 远程凭据保险箱；`Clone` 共享同一份连接池与密钥缓存。
#[derive(Clone)]
pub struct RemoteVault {
    /// SQLite 连接池，与目标簿共用。
    pool: SqlitePool,
    /// 惰性解析的主密钥缓存；用 `Arc` 保存，避免 `DbMasterKey` 需要 `Clone`。
    key: Arc<Mutex<Option<Arc<DbMasterKey>>>>,
}

impl RemoteVault {
    /// 绑定连接池；此时不访问数据库，构造是常量级操作。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool, key: Arc::new(Mutex::new(None)) }
    }

    /// 加密并写入一条明文，返回新的 `credential_ref`。
    ///
    /// 调用方拿到引用后再写进 `remote_targets.credential_ref`；两表没有外键，
    /// 由命令层负责“先落凭据、再落目标”的顺序，失败时由命令层清理孤儿。
    pub async fn put(&self, secret: &str) -> Result<String, TeamserverError> {
        let key = self.key().await?;
        let ciphertext = key.encrypt(secret.as_bytes())?;
        let credential_ref = random_ref()?;
        sqlx::query(
            "INSERT INTO remote_credentials (credential_ref, ciphertext, created_at_ms) \
             VALUES (?, ?, ?)",
        )
        .bind(&credential_ref)
        .bind(&ciphertext)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        tracing::debug!(
            target: super::REMOTE_LOG_TARGET,
            credential_ref = %ref_prefix(&credential_ref),
            "远程凭据已写入保险箱"
        );
        Ok(credential_ref)
    }

    /// 读取并解密；引用不存在返回 `None`。
    ///
    /// 明文容器用 [`Zeroizing<String>`]：调用方用完即析构，缓冲区会被清零，
    /// 不会在堆上留下可被内存扫描捡到的密码。
    pub async fn get(
        &self,
        credential_ref: &str,
    ) -> Result<Option<Zeroizing<String>>, TeamserverError> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT ciphertext FROM remote_credentials WHERE credential_ref = ?")
                .bind(credential_ref)
                .fetch_optional(&self.pool)
                .await?;
        let Some((ciphertext,)) = row else {
            return Ok(None);
        };
        let key = self.key().await?;
        let mut plain = key.decrypt(&ciphertext)?;
        // 把解密结果从 Zeroizing<Vec<u8>> 里整个搬走，避免再复制一份明文；
        // 源容器此时只剩空 Vec，随后的 String 转换失败分支会主动清零。
        let bytes = std::mem::take(&mut *plain);
        match String::from_utf8(bytes) {
            Ok(text) => Ok(Some(Zeroizing::new(text))),
            Err(error) => {
                let mut bytes = error.into_bytes();
                bytes.zeroize();
                Err(TeamserverError::Internal("远程凭据解密结果不是合法 UTF-8".to_owned()))
            }
        }
    }

    /// 引用是否存在；不解密，供 `remote_has_credential` 之类的轻量查询使用。
    pub async fn exists(&self, credential_ref: &str) -> Result<bool, TeamserverError> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT 1 FROM remote_credentials WHERE credential_ref = ?")
                .bind(credential_ref)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some())
    }

    /// 删除引用；幂等，重复删除不报错。
    pub async fn delete(&self, credential_ref: &str) -> Result<(), TeamserverError> {
        sqlx::query("DELETE FROM remote_credentials WHERE credential_ref = ?")
            .bind(credential_ref)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 取主密钥（首次调用时解析并缓存）。
    ///
    /// 用 `tokio::sync::Mutex` 而不是 `OnceLock`：兜底路径要“读设置 → 可能生成 → 写设置”，
    /// 必须整体串行，否则两个并发首次写入可能各自生成一把密钥，后写覆盖先写，
    /// 先加密的数据就再也解不开了。
    async fn key(&self) -> Result<Arc<DbMasterKey>, TeamserverError> {
        let mut guard = self.key.lock().await;
        if let Some(key) = guard.as_ref() {
            return Ok(Arc::clone(key));
        }
        let settings = SettingsRepository::new(self.pool.clone());
        let resolved = match settings.load_db_master_key().await? {
            Some(key) => key,
            None => match settings.get(FALLBACK_KEY_SETTING).await? {
                Some(hex) => DbMasterKey::from_hex(&hex)?,
                None => {
                    let key = DbMasterKey::random()?;
                    settings.set(FALLBACK_KEY_SETTING, &key.to_hex()).await?;
                    key
                }
            },
        };
        let resolved = Arc::new(resolved);
        *guard = Some(Arc::clone(&resolved));
        Ok(resolved)
    }
}

/// 生成 32 位小写十六进制引用。
fn random_ref() -> Result<String, TeamserverError> {
    use std::fmt::Write as _;

    let mut raw = [0u8; REF_RANDOM_BYTES];
    getrandom::fill(&mut raw)?;
    let mut out = String::with_capacity(REF_RANDOM_BYTES * 2);
    for byte in raw {
        // 固定两位小写，16 字节正好拼成 32 字符。
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

/// 日志用引用前缀；只取前 8 个字符，不足以还原完整引用。
fn ref_prefix(credential_ref: &str) -> String {
    credential_ref.chars().take(REF_LOG_PREFIX_CHARS).collect()
}

/// 当前 Unix 毫秒时间戳；时钟早于 1970 时按 0 处理。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartlink_database::Database;

    #[tokio::test]
    async fn put_get_delete_roundtrip() {
        let db = Database::connect_in_memory().await.expect("内存库必须能打开");
        let vault = RemoteVault::new(db.pool().clone());

        let credential_ref = vault.put("p@ssw0rd-测试").await.expect("写入凭据必须成功");
        assert_eq!(credential_ref.len(), REF_RANDOM_BYTES * 2);
        assert!(vault.exists(&credential_ref).await.expect("exists 必须成功"));

        let plain = vault
            .get(&credential_ref)
            .await
            .expect("读取凭据必须成功")
            .expect("刚写入的引用必须能读到");
        assert_eq!(plain.as_str(), "p@ssw0rd-测试");

        vault.delete(&credential_ref).await.expect("删除凭据必须成功");
        assert!(!vault.exists(&credential_ref).await.expect("exists 必须成功"));
        assert!(vault.get(&credential_ref).await.expect("读取必须成功").is_none());
    }
}
