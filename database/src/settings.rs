//! 通用键值设置表（`ts_settings`）的持久化。
//!
//! 用途：保存界面里配置的 AI 供应商、默认供应商与 API 密钥。按用户明确要求，
//! 密钥与其它字段一样以明文写入本地 SQLite；拿到 `.sqlite` 文件即可读走，
//! 这里不做任何加密，界面必须把这一点写清楚。

use std::collections::HashMap;

use red_cell_common::config::AiProviderConfig;
use sqlx::SqlitePool;
use tracing::{debug, instrument};

use super::crypto::DbMasterKey;
use super::error::TeamserverError;

/// 供应商列表在设置表里的键名；值是 `AiProviderConfig` 数组的 JSON。
pub const KEY_AI_PROVIDERS: &str = "ai.providers_json";

/// 默认供应商在设置表里的键名；值是供应商 ID。
pub const KEY_AI_DEFAULT_PROVIDER: &str = "ai.default_provider";

/// 单条密钥的键名前缀；完整键为 `ai.secret.<provider_id>`。
pub const KEY_AI_SECRET_PREFIX: &str = "ai.secret.";

/// 数据库主密钥在设置表里的键名；值是 32 字节密钥的 64 位小写十六进制。
pub const KEY_DB_MASTER_KEY: &str = "db.master_key";

/// `ts_settings` 的读写入口。
#[derive(Clone, Debug)]
pub struct SettingsRepository {
    /// 连接池；克隆成本很低，仓储对象可以随手复制。
    pool: SqlitePool,
}

impl SettingsRepository {
    /// 绑定连接池。
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    // ─── 通用键值操作 ──────────────────────────────────────────────────────────

    /// 读取一个键；不存在时返回 `None`。
    #[instrument(skip(self), fields(key = %key))]
    pub async fn get(&self, key: &str) -> Result<Option<String>, TeamserverError> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value FROM ts_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(TeamserverError::Sqlx)?;
        Ok(row.map(|(value,)| value))
    }

    /// 写入或覆盖一个键。
    ///
    /// 允许明文：AI 密钥与数据库主密钥都按用户要求直接存在这里。
    /// 界面与日志不得整串回显密钥，避免截图或日志泄露。
    #[instrument(skip(self), fields(key = %key))]
    pub async fn set(&self, key: &str, value: &str) -> Result<(), TeamserverError> {
        sqlx::query(
            "INSERT INTO ts_settings (key, value, updated_at) VALUES (?, ?, unixepoch()) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = unixepoch()",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await
        .map_err(TeamserverError::Sqlx)?;
        debug!(key, "settings row written");
        Ok(())
    }

    /// 读出数据库主密钥；从未初始化过时返回 `None`。
    ///
    /// 值按约定是 64 位十六进制文本，解析失败说明库被手工改坏，直接报错。
    pub async fn load_db_master_key(&self) -> Result<Option<DbMasterKey>, TeamserverError> {
        let Some(raw) = self.get(KEY_DB_MASTER_KEY).await? else {
            return Ok(None);
        };
        Ok(Some(DbMasterKey::from_hex(&raw)?))
    }

    /// 保存数据库主密钥（64 位小写十六进制）。
    pub async fn save_db_master_key(&self, key: &DbMasterKey) -> Result<(), TeamserverError> {
        self.set(KEY_DB_MASTER_KEY, &key.to_hex()).await
    }

    /// 删除一个键；键不存在也算成功。
    #[instrument(skip(self), fields(key = %key))]
    pub async fn delete(&self, key: &str) -> Result<(), TeamserverError> {
        sqlx::query("DELETE FROM ts_settings WHERE key = ?")
            .bind(key)
            .execute(&self.pool)
            .await
            .map_err(TeamserverError::Sqlx)?;
        Ok(())
    }

    /// 一次读出全部键值，启动时用来收敛 AI 配置。
    #[instrument(skip(self))]
    pub async fn load_all(&self) -> Result<HashMap<String, String>, TeamserverError> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM ts_settings")
            .fetch_all(&self.pool)
            .await
            .map_err(TeamserverError::Sqlx)?;
        Ok(rows.into_iter().collect())
    }

    /// 只读出指定键名前缀的键值，避免把大体积缩略图等无关行整表读入内存。
    #[instrument(skip(self))]
    pub async fn list_by_prefix(
        &self,
        prefix: &str,
    ) -> Result<HashMap<String, String>, TeamserverError> {
        let escaped = escape_like_prefix(prefix);
        let pattern = format!("{escaped}%");
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT key, value FROM ts_settings WHERE key LIKE ? ESCAPE '\\'")
                .bind(pattern)
                .fetch_all(&self.pool)
                .await
                .map_err(TeamserverError::Sqlx)?;
        Ok(rows.into_iter().collect())
    }

    // ─── AI 供应商 ─────────────────────────────────────────────────────────────

    /// 读出界面保存的供应商列表；从未保存过时返回 `None`。
    #[instrument(skip(self))]
    pub async fn load_ai_providers(
        &self,
    ) -> Result<Option<Vec<AiProviderConfig>>, TeamserverError> {
        let Some(raw) = self.get(KEY_AI_PROVIDERS).await? else {
            return Ok(None);
        };
        let providers = serde_json::from_str(&raw)?;
        Ok(Some(providers))
    }

    /// 覆盖保存供应商列表（非秘密字段，明文 JSON）。
    #[instrument(skip(self, providers), fields(count = providers.len()))]
    pub async fn save_ai_providers(
        &self,
        providers: &[AiProviderConfig],
    ) -> Result<(), TeamserverError> {
        let json = serde_json::to_string(providers)?;
        self.set(KEY_AI_PROVIDERS, &json).await
    }

    /// 读出默认供应商 ID。
    #[instrument(skip(self))]
    pub async fn load_ai_default_provider(&self) -> Result<Option<String>, TeamserverError> {
        self.get(KEY_AI_DEFAULT_PROVIDER).await
    }

    /// 保存默认供应商 ID。
    #[instrument(skip(self), fields(provider = %provider_id))]
    pub async fn save_ai_default_provider(&self, provider_id: &str) -> Result<(), TeamserverError> {
        self.set(KEY_AI_DEFAULT_PROVIDER, provider_id).await
    }

    // ─── AI 密钥（明文落库） ───────────────────────────────────────────────────

    /// 拼出某个供应商的密钥键名。
    fn secret_key(provider_id: &str) -> String {
        format!("{KEY_AI_SECRET_PREFIX}{provider_id}")
    }

    /// 保存一个供应商密钥。
    ///
    /// 按用户要求明文直存，不加密、不做哈希：一句
    /// `SELECT value FROM ts_settings` 就能看到完整 key。调用方必须保证不在
    /// 日志里回显这个值，界面只展示末四位。
    #[instrument(skip(self, secret), fields(provider = %provider_id))]
    pub async fn save_ai_secret(
        &self,
        provider_id: &str,
        secret: &str,
    ) -> Result<(), TeamserverError> {
        self.set(&Self::secret_key(provider_id), secret).await
    }

    /// 读出某个供应商的密钥；没有配置时返回 `None`。
    ///
    /// 返回的字符串只在内存里存活，调用方不得写入日志或整串回显到界面。
    #[instrument(skip(self), fields(provider = %provider_id))]
    pub async fn load_ai_secret(
        &self,
        provider_id: &str,
    ) -> Result<Option<String>, TeamserverError> {
        self.get(&Self::secret_key(provider_id)).await
    }

    /// 删除某个供应商的密钥；供应商被界面删掉时调用。
    #[instrument(skip(self), fields(provider = %provider_id))]
    pub async fn delete_ai_secret(&self, provider_id: &str) -> Result<(), TeamserverError> {
        self.delete(&Self::secret_key(provider_id)).await
    }

    /// 读出全部供应商密钥，供 AI 运行期按 ID 取用。
    ///
    /// 明文存储，直接按 `ai.secret.` 前缀收集；空值等于没配，跳过。
    #[instrument(skip(self))]
    pub async fn load_ai_secrets(&self) -> Result<HashMap<String, String>, TeamserverError> {
        let all = self.list_by_prefix(KEY_AI_SECRET_PREFIX).await?;
        let mut secrets = HashMap::new();
        for (key, value) in all {
            let Some(provider_id) = key.strip_prefix(KEY_AI_SECRET_PREFIX) else {
                continue;
            };
            if !value.is_empty() {
                secrets.insert(provider_id.to_owned(), value);
            }
        }
        Ok(secrets)
    }
}

/// 转义 SQLite `LIKE` 模式里的通配符，保证前缀按字面匹配。
fn escape_like_prefix(prefix: &str) -> String {
    let mut escaped = String::with_capacity(prefix.len() + 1);
    for character in prefix.chars() {
        if matches!(character, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    /// 起一个内存库，并返回可用的仓储。
    async fn test_repo() -> SettingsRepository {
        let db = Database::connect_in_memory().await.expect("db");
        SettingsRepository::new(db.pool().clone())
    }

    #[tokio::test]
    async fn settings_roundtrip_and_overwrite() {
        let repo = test_repo().await;

        assert!(repo.get("demo.key").await.expect("get empty").is_none());
        repo.set("demo.key", "first").await.expect("set");
        assert_eq!(repo.get("demo.key").await.expect("get").as_deref(), Some("first"));

        // 同一键再写一次必须覆盖，而不是插入第二行。
        repo.set("demo.key", "second").await.expect("overwrite");
        assert_eq!(repo.get("demo.key").await.expect("get").as_deref(), Some("second"));

        let all = repo.load_all().await.expect("load_all");
        assert_eq!(all.len(), 1, "覆盖写不能多出行");

        repo.delete("demo.key").await.expect("delete");
        assert!(repo.get("demo.key").await.expect("get deleted").is_none());
    }

    #[tokio::test]
    async fn ai_secret_roundtrip_is_plaintext_at_rest() {
        let repo = test_repo().await;

        assert!(repo.load_ai_secret("deepseek").await.expect("empty").is_none());
        repo.save_ai_secret("deepseek", "sk-plain-demo").await.expect("save");

        assert_eq!(
            repo.load_ai_secret("deepseek").await.expect("load").as_deref(),
            Some("sk-plain-demo")
        );

        // 用户明确要求明文保存：库里读到的就是完整 key，这是刻意行为，
        // 不是漏加密。任何“顺手加密”的改动都要先回到用户确认。
        let raw = repo.get("ai.secret.deepseek").await.expect("raw").expect("row");
        assert_eq!(raw, "sk-plain-demo", "密钥按约定必须明文落库");

        let secrets = repo.load_ai_secrets().await.expect("load_all secrets");
        assert_eq!(secrets.get("deepseek").map(String::as_str), Some("sk-plain-demo"));

        repo.delete_ai_secret("deepseek").await.expect("delete");
        assert!(repo.load_ai_secret("deepseek").await.expect("gone").is_none());
    }

    #[tokio::test]
    async fn list_by_prefix_only_reads_matching_keys() {
        let repo = test_repo().await;
        repo.set("ai.secret.alpha", "sk-alpha").await.expect("set");
        repo.set("remote.thumb.agent://00000001", "data:image/jpeg;base64,AAAA")
            .await
            .expect("set");
        repo.set("aiXsecret.beta", "sk-beta").await.expect("set");

        let secrets = repo.list_by_prefix("ai.secret.").await.expect("prefix query");
        assert_eq!(secrets.len(), 1, "只应返回前缀命中的键");
        assert_eq!(secrets.get("ai.secret.alpha").map(String::as_str), Some("sk-alpha"));
    }
    #[tokio::test]
    async fn provider_json_does_not_contain_secret() {
        let repo = test_repo().await;

        let provider = AiProviderConfig {
            id: "demo".into(),
            label: "Demo".into(),
            kind: "openai".into(),
            base_url: "https://example.invalid/v1".into(),
            api_key_env: "RC_AI_API_KEY".into(),
            api_key_file: String::new(),
            models: vec!["demo-model".into()],
            default_model: "demo-model".into(),
            max_tokens: 8192,
            context_window_tokens: None,
            output_reserve_tokens: None,
            input_price_per_million: None,
            output_price_per_million: None,
            cached_input_price_per_million: None,
            vision: None,
        };
        repo.save_ai_providers(std::slice::from_ref(&provider)).await.expect("save");
        repo.save_ai_secret("demo", "sk-should-not-leak").await.expect("save secret");

        let raw = repo.get(KEY_AI_PROVIDERS).await.expect("raw").expect("row");
        assert!(!raw.contains("sk-should-not-leak"), "供应商 JSON 里不得出现密钥");

        let loaded = repo.load_ai_providers().await.expect("load").expect("some");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "demo");
    }
}
