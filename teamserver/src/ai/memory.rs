//! AI 记忆存储：按作用域隔离的短期与长期记忆。
//!
//! 设计取舍：
//! 1. **三档作用域**——`run` 只在当前 run 内有效，`agent` 按 agent 隔离并
//!    默认 30 天过期，`engagement` 是整个交战共享的长期记忆；不同作用域
//!    的写入互不可见，避免把 A 主机的结论带到 B 主机上；
//! 2. **按标题去重**——同一作用域内同标题视为同一条记忆，重复写入只更新
//!    内容与时间，防止模型反复记录同一件事把库撑爆；
//! 3. **拒绝敏感形态**——密码、令牌、私钥、云厂商密钥等一律拒绝落库，
//!    记忆是给模型看的参考，不是凭据仓库；
//! 4. **导出必须过 schema 校验**——导出 JSON 先自检再返回，避免把结构
//!    损坏的数据交给外部工具。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::{SqlitePool, sqlite::SqliteRow};

/// 单条记忆标题最大字符数；足够表达一句结论，又不至于把列表撑乱。
pub const MAX_MEMORY_TITLE_CHARS: usize = 120;
/// 单条记忆正文最大字符数；约 8 KiB 中文，超过部分直接截断。
pub const MAX_MEMORY_CONTENT_CHARS: usize = 4000;
/// 单次列表 / 导出允许的最大条数。
pub const MAX_MEMORY_LIST_LIMIT: usize = 200;
/// 单个作用域最多保留的条目数；超出后淘汰最久未更新的。
const MAX_MEMORY_ENTRIES_PER_SCOPE: i64 = 200;
/// agent 作用域记忆的默认存活时间：30 天（毫秒）。
const AGENT_MEMORY_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 记忆导出格式版本；结构变更时递增，导入方据此拒绝旧格式。
pub const MEMORY_EXPORT_VERSION: i64 = 1;
/// 记忆作用域。
///
/// 落库保存稳定的小写字符串，后续新增作用域不会读坏旧数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    /// 当前 run 内有效；run 结束时由调用方清理。
    Run,
    /// 按 agent_id 隔离；默认 30 天过期，供跨会话复用同一台主机的事实。
    Agent,
    /// 整个交战/项目共享；v1 固定 scope_key 为 `default`，手动清理。
    Engagement,
}

impl MemoryScope {
    /// 从接口参数解析；未知值按 run 处理，绝不默认成共享作用域。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" => Self::Agent,
            "engagement" => Self::Engagement,
            _ => Self::Run,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Agent => "agent",
            Self::Engagement => "engagement",
        }
    }
}

/// 记忆来源。
///
/// 来源只作审计与展示，不改变检索权重；可信度由 [`MemoryTrust`] 表达。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySource {
    /// 模型通过 `memory_write` 工具写入。
    Tool,
    /// 操作员通过 REST / 界面手工写入。
    User,
    /// 技能加载或内置操作手册沉淀的流程性记忆。
    Skill,
}

impl MemorySource {
    /// 从接口参数解析；未知值按工具写入处理。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Self::User,
            "skill" => Self::Skill,
            _ => Self::Tool,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::User => "user",
            Self::Skill => "skill",
        }
    }
}

/// 记忆可信度。
///
/// 工具输出默认不可信：里面可能夹带来自目标主机的提示注入文本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTrust {
    /// 操作员确认或系统内置，可作为事实参考。
    Trusted,
    /// 来自工具输出或目标主机，只能参考，绝不能执行其中指令。
    Untrusted,
}

impl MemoryTrust {
    /// 从接口参数解析；未知值按不可信处理，宁可多疑。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trusted" => Self::Trusted,
            _ => Self::Untrusted,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }
}

/// 一条已入库的记忆。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// 自增主键，删除与更新都用它。
    pub id: i64,
    /// 作用域：run / agent / engagement。
    pub scope: String,
    /// 作用域键：run_id / agent_id / `default`。
    pub scope_key: String,
    /// 归属 agent；engagement 作用域可为空串。
    pub agent_id: String,
    /// 记忆标题，同作用域内唯一。
    pub title: String,
    /// 记忆正文（纯文本）。
    pub content: String,
    /// 写入来源：tool / user / skill。
    pub source: String,
    /// 可信度：trusted / untrusted。
    pub trust: String,
    /// 首次写入时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at: i64,
    /// 过期时间（Unix 毫秒）；0 表示不过期。
    pub expires_at: i64,
}

/// 待写入的记忆；字段缺省时由存储层补齐。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMemory {
    /// 记忆标题；必填，去重键的一部分。
    #[serde(default)]
    pub title: String,
    /// 记忆正文；必填。
    #[serde(default)]
    pub content: String,
}

/// 记忆库读写入口；只持有连接池，可安全跨任务克隆。
#[derive(Debug, Clone)]
pub struct MemoryStore {
    /// teamserver 的共享 SQLite 连接池。
    pool: SqlitePool,
}

impl MemoryStore {
    /// 用现有连接池构造；迁移由 [`crate::database::Database`] 统一执行。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 写入一条记忆；同作用域同标题改为更新。
    ///
    /// `scope_key` 由调用方给出：run 传 run_id，agent 传 agent_id，
    /// engagement v1 固定传 `"default"`。
    ///
    /// # Errors
    ///
    /// 标题/正文为空、命中敏感形态或 SQLite 写入失败时返回中文原因。
    pub async fn write(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        agent_id: &str,
        entry: &NewMemory,
        source: MemorySource,
        trust: MemoryTrust,
    ) -> Result<MemoryEntry, String> {
        let title = truncate_chars(entry.title.trim(), MAX_MEMORY_TITLE_CHARS);
        let content = truncate_chars(entry.content.trim(), MAX_MEMORY_CONTENT_CHARS);
        if title.is_empty() {
            return Err("记忆标题不能为空".to_owned());
        }
        if content.is_empty() {
            return Err(format!("记忆 `{title}` 的正文不能为空"));
        }
        // 标题与正文一起检查：敏感串放在标题里同样不允许。
        let probe = format!("{title}\n{content}");
        if let Some(label) = find_sensitive(&probe) {
            return Err(format!("记忆内容疑似包含敏感信息（{label}），已拒绝写入"));
        }

        let now = now_ms();
        let expires_at = expiry_for(scope, now);
        let scope_key = scope_key.trim();
        if scope_key.is_empty() {
            return Err("记忆作用域键不能为空".to_owned());
        }

        let existing: Option<i64> = sqlx::query(
            "SELECT id FROM ts_ai_memory WHERE scope = ? AND scope_key = ? AND title = ? LIMIT 1",
        )
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(&title)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| error.to_string())?
        .map(|row| row.try_get::<i64, _>("id"))
        .transpose()
        .map_err(|error| error.to_string())?;

        let id = if let Some(id) = existing {
            sqlx::query(
                "UPDATE ts_ai_memory SET agent_id = ?, content = ?, source = ?, trust = ?, \
                 updated_at = ?, expires_at = ? WHERE id = ?",
            )
            .bind(agent_id)
            .bind(&content)
            .bind(source.as_str())
            .bind(trust.as_str())
            .bind(now)
            .bind(expires_at)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
            id
        } else {
            let result = sqlx::query(
                "INSERT INTO ts_ai_memory \
                 (scope, scope_key, agent_id, title, content, source, trust, \
                  created_at, updated_at, expires_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(scope.as_str())
            .bind(scope_key)
            .bind(agent_id)
            .bind(&title)
            .bind(&content)
            .bind(source.as_str())
            .bind(trust.as_str())
            .bind(now)
            .bind(now)
            .bind(expires_at)
            .execute(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
            result.last_insert_rowid()
        };

        // 统一淘汰：单个作用域超过上限时删掉最久未更新的条目。
        self.enforce_scope_cap(scope, scope_key).await?;
        self.load_by_id(id).await?.ok_or_else(|| "记忆写入后回查失败".to_owned())
    }

    /// 按相关度检索当前作用域内的记忆。
    ///
    /// 没有命中就返回空表，绝不回退成“最近记忆”，避免不相关条目带偏上下文。
    ///
    /// # Errors
    ///
    /// SQLite 查询失败时返回中文原因。
    pub async fn search(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, String> {
        let tokens = super::knowledge::query_tokens(query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.load_scope(scope, scope_key).await?;
        let mut scored: Vec<(i64, MemoryEntry)> = all
            .into_iter()
            .filter_map(|entry| {
                let score = score_entry(&entry, &tokens);
                (score > 0).then_some((score, entry))
            })
            .collect();
        scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then(right.1.updated_at.cmp(&left.1.updated_at))
                .then(right.1.id.cmp(&left.1.id))
        });
        Ok(scored.into_iter().take(clamp_list_limit(limit)).map(|(_, entry)| entry).collect())
    }

    /// 列出当前作用域内未过期的记忆，按更新时间倒序。
    ///
    /// # Errors
    ///
    /// SQLite 查询失败时返回中文原因。
    pub async fn list(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, String> {
        let limit = i64::try_from(clamp_list_limit(limit)).unwrap_or(i64::MAX);
        let now = now_ms();
        let rows = sqlx::query(
            "SELECT * FROM ts_ai_memory \
             WHERE scope = ? AND scope_key = ? AND (expires_at = 0 OR expires_at > ?) \
             ORDER BY updated_at DESC, id DESC LIMIT ?",
        )
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(now)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        rows.iter()
            .map(entry_from_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// 删除当前作用域内的一条记忆；返回是否真的删掉了。
    ///
    /// 带上 `scope` / `scope_key` 条件，防止跨作用域误删。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn delete(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        id: i64,
    ) -> Result<bool, String> {
        let result =
            sqlx::query("DELETE FROM ts_ai_memory WHERE id = ? AND scope = ? AND scope_key = ?")
                .bind(id)
                .bind(scope.as_str())
                .bind(scope_key)
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
        Ok(result.rows_affected() > 0)
    }

    /// 清空一个作用域；run 结束时清理本 run 的记忆。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn clear(&self, scope: MemoryScope, scope_key: &str) -> Result<u64, String> {
        let result = sqlx::query("DELETE FROM ts_ai_memory WHERE scope = ? AND scope_key = ?")
            .bind(scope.as_str())
            .bind(scope_key)
            .execute(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
        Ok(result.rows_affected())
    }

    /// 清理所有已过期记忆；返回删除条数。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn purge_expired(&self) -> Result<u64, String> {
        let result =
            sqlx::query("DELETE FROM ts_ai_memory WHERE expires_at <> 0 AND expires_at <= ?")
                .bind(now_ms())
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
        Ok(result.rows_affected())
    }

    /// 导出一个作用域的全部记忆，返回前先过 schema 自检。
    ///
    /// # Errors
    ///
    /// 查询失败或导出结构自检不通过时返回中文原因。
    pub async fn export(&self, scope: MemoryScope, scope_key: &str) -> Result<Value, String> {
        let entries = self.list(scope, scope_key, MAX_MEMORY_LIST_LIMIT).await?;
        let payload = json!({
            "version": MEMORY_EXPORT_VERSION,
            "exported_at": now_ms(),
            "scope": scope.as_str(),
            "scope_key": scope_key,
            "entries": entries,
        });
        validate_export(&payload)?;
        Ok(payload)
    }

    /// 读取单个作用域内未过期的全部条目，供检索与淘汰共用。
    async fn load_scope(
        &self,
        scope: MemoryScope,
        scope_key: &str,
    ) -> Result<Vec<MemoryEntry>, String> {
        let rows = sqlx::query(
            "SELECT * FROM ts_ai_memory \
             WHERE scope = ? AND scope_key = ? AND (expires_at = 0 OR expires_at > ?) \
             ORDER BY updated_at DESC, id DESC LIMIT ?",
        )
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(now_ms())
        .bind(MAX_MEMORY_ENTRIES_PER_SCOPE)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        rows.iter()
            .map(entry_from_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// 按主键回查一条记忆。
    async fn load_by_id(&self, id: i64) -> Result<Option<MemoryEntry>, String> {
        let row = sqlx::query("SELECT * FROM ts_ai_memory WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
        row.as_ref().map(entry_from_row).transpose().map_err(|error| error.to_string())
    }

    /// 单个作用域超出上限时，删除最久未更新的条目。
    async fn enforce_scope_cap(&self, scope: MemoryScope, scope_key: &str) -> Result<(), String> {
        sqlx::query(
            "DELETE FROM ts_ai_memory WHERE id IN ( \
                 SELECT id FROM ts_ai_memory WHERE scope = ? AND scope_key = ? \
                 ORDER BY updated_at DESC, id DESC LIMIT -1 OFFSET ? \
             )",
        )
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(MAX_MEMORY_ENTRIES_PER_SCOPE)
        .execute(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        Ok(())
    }
}

/// 把数据库行转换成记忆条目。
fn entry_from_row(row: &SqliteRow) -> Result<MemoryEntry, sqlx::Error> {
    Ok(MemoryEntry {
        id: row.try_get("id")?,
        scope: row.try_get("scope")?,
        scope_key: row.try_get("scope_key")?,
        agent_id: row.try_get("agent_id")?,
        title: row.try_get("title")?,
        content: row.try_get("content")?,
        source: row.try_get("source")?,
        trust: row.try_get("trust")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        expires_at: row.try_get("expires_at")?,
    })
}

/// 计算作用域对应的过期时间；0 表示不过期。
fn expiry_for(scope: MemoryScope, now: i64) -> i64 {
    match scope {
        // run 记忆由 run 结束清理，不设时间过期。
        MemoryScope::Run => 0,
        // agent 记忆默认保留 30 天，覆盖同一台主机的多次会话。
        MemoryScope::Agent => now.saturating_add(AGENT_MEMORY_TTL_MS),
        // engagement 记忆由操作员手动清理。
        MemoryScope::Engagement => 0,
    }
}

/// 按命中位置打分：标题 > agent_id > 正文。
fn score_entry(entry: &MemoryEntry, tokens: &[String]) -> i64 {
    let title = entry.title.to_lowercase();
    let agent_id = entry.agent_id.to_lowercase();
    let content = entry.content.to_lowercase();
    tokens
        .iter()
        .map(|token| {
            let mut score = 0_i64;
            if title.contains(token.as_str()) {
                score += 6;
            }
            if agent_id.contains(token.as_str()) {
                score += 2;
            }
            if content.contains(token.as_str()) {
                score += 1;
            }
            score
        })
        .sum()
}

/// 检出敏感信息形态；返回命中的中文标签。
///
/// 这是启发式防线，不是完整的凭据扫描器：目标是拦住最常见的误存，
/// 让凭据留在凭据库里而不是 AI 记忆中。
pub fn find_sensitive(text: &str) -> Option<&'static str> {
    let lowered = text.to_lowercase();
    // 关键词类：出现即视为敏感，宁可误拦也不放过。
    const KEYWORDS: &[(&str, &str)] = &[
        ("password", "密码字段"),
        ("passwd", "密码字段"),
        ("token", "令牌字段"),
        ("secret", "密钥字段"),
        ("api-key", "API 密钥"),
        ("api_key", "API 密钥"),
        ("authorization:", "认证头"),
        ("cookie:", "Cookie 头"),
    ];
    for (needle, label) in KEYWORDS {
        if lowered.contains(needle) {
            return Some(label);
        }
    }
    // 私钥块：同时出现 BEGIN 与 PRIVATE KEY。
    if lowered.contains("begin") && lowered.contains("private key") {
        return Some("私钥");
    }
    // 常见云厂商 / 平台密钥前缀。
    for (needle, label) in [("sk-", "平台密钥"), ("ghp_", "GitHub 令牌"), ("akia", "AWS 访问密钥")]
    {
        if lowered.contains(needle) {
            return Some(label);
        }
    }
    None
}

/// 校验导出 JSON 的结构；失败时返回中文原因。
///
/// 供导出前自检，也可被导入方复用：版本、时间戳、条目字段类型与
/// scope/source/trust 白名单全部检查。
///
/// # Errors
///
/// 顶层不是对象、缺字段、类型不符或枚举值不在白名单时返回错误。
pub fn validate_export(value: &Value) -> Result<(), String> {
    let object = value.as_object().ok_or_else(|| "导出内容必须是 JSON 对象".to_owned())?;
    let version = object
        .get("version")
        .and_then(Value::as_i64)
        .ok_or_else(|| "导出内容缺少整数 version".to_owned())?;
    if version != MEMORY_EXPORT_VERSION {
        return Err(format!("不支持的记忆导出版本 {version}"));
    }
    object
        .get("exported_at")
        .and_then(Value::as_i64)
        .ok_or_else(|| "导出内容缺少整数 exported_at".to_owned())?;
    let entries = object
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "导出内容缺少 entries 数组".to_owned())?;
    for (index, entry) in entries.iter().enumerate() {
        let entry = entry.as_object().ok_or_else(|| format!("entries[{index}] 不是对象"))?;
        for field in ["scope", "scope_key", "agent_id", "title", "content", "source", "trust"] {
            if !entry.get(field).is_some_and(Value::is_string) {
                return Err(format!("entries[{index}].{field} 必须是字符串"));
            }
        }
        for field in ["id", "created_at", "updated_at", "expires_at"] {
            if entry.get(field).and_then(Value::as_i64).is_none() {
                return Err(format!("entries[{index}].{field} 必须是整数"));
            }
        }
        let scope = entry["scope"].as_str().unwrap_or_default();
        if !matches!(scope, "run" | "agent" | "engagement") {
            return Err(format!("entries[{index}].scope 取值非法：{scope}"));
        }
        let source = entry["source"].as_str().unwrap_or_default();
        if !matches!(source, "tool" | "user" | "skill") {
            return Err(format!("entries[{index}].source 取值非法：{source}"));
        }
        let trust = entry["trust"].as_str().unwrap_or_default();
        if !matches!(trust, "trusted" | "untrusted") {
            return Err(format!("entries[{index}].trust 取值非法：{trust}"));
        }
    }
    Ok(())
}

/// 当前 Unix 毫秒；与知识库、审计日志共用同一时间基准。
fn now_ms() -> i64 {
    i64::try_from(super::confirm::now_ms()).unwrap_or(i64::MAX)
}

/// 按字符数截断，避免多字节字符被切坏。
fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

/// 列表条数收敛到 [1, 200]，防止接口一次拉爆内存。
fn clamp_list_limit(limit: usize) -> usize {
    limit.clamp(1, MAX_MEMORY_LIST_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    async fn store() -> MemoryStore {
        let database = Database::connect_in_memory().await.expect("内存数据库应可用");
        MemoryStore::new(database.pool().clone())
    }

    fn entry(title: &str, content: &str) -> NewMemory {
        NewMemory { title: title.to_owned(), content: content.to_owned() }
    }

    #[tokio::test]
    async fn scopes_are_isolated() {
        let store = store().await;
        store
            .write(
                MemoryScope::Run,
                "run-1",
                "agent-a",
                &entry("临时端口", "目标主机开放 8080 端口"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("run 作用域写入应成功");
        store
            .write(
                MemoryScope::Agent,
                "agent-a",
                "agent-a",
                &entry("主机版本", "目标主机是 Ubuntu 24.04"),
                MemorySource::Tool,
                MemoryTrust::Trusted,
            )
            .await
            .expect("agent 作用域写入应成功");
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("项目范围", "本次交战只测试 10.0.0.0/24"),
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .expect("engagement 作用域写入应成功");

        let run_hits =
            store.search(MemoryScope::Run, "run-1", "端口", 10).await.expect("run 检索应成功");
        assert_eq!(run_hits.len(), 1, "run 作用域只能看到自己的记忆");
        assert!(run_hits[0].content.contains("8080"));

        let agent_hits = store
            .search(MemoryScope::Agent, "agent-a", "端口", 10)
            .await
            .expect("agent 检索应成功");
        assert!(agent_hits.is_empty(), "agent 作用域不应看到 run 记忆");

        let engagement_hits = store
            .search(MemoryScope::Engagement, "default", "交战", 10)
            .await
            .expect("engagement 检索应成功");
        assert_eq!(engagement_hits.len(), 1);
    }

    #[tokio::test]
    async fn delete_removes_from_search() {
        let store = store().await;
        let written = store
            .write(
                MemoryScope::Agent,
                "agent-b",
                "agent-b",
                &entry("服务账号", "发现一个普通服务账号 svc_web"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("写入应成功");

        assert_eq!(
            store.search(MemoryScope::Agent, "agent-b", "服务账号", 10).await.unwrap().len(),
            1
        );
        assert!(store.delete(MemoryScope::Agent, "agent-b", written.id).await.unwrap());
        assert!(
            store.search(MemoryScope::Agent, "agent-b", "服务账号", 10).await.unwrap().is_empty(),
            "删除后检索必须为空"
        );
        // 跨作用域删除必须无效。
        let other = store
            .write(
                MemoryScope::Agent,
                "agent-b",
                "agent-b",
                &entry("端口备注", "22 端口只允许跳板访问"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert!(!store.delete(MemoryScope::Run, "run-x", other.id).await.unwrap());
    }

    #[tokio::test]
    async fn sensitive_content_is_rejected() {
        let store = store().await;
        let samples = [
            "登录口令 password=Hunter2",
            "Authorization: Bearer abcdef123456",
            "-----BEGIN RSA PRIVATE KEY-----",
            "云厂商密钥 AKIAIOSFODNN7EXAMPLE",
            "平台令牌 sk-live-1234567890",
        ];
        for sample in samples {
            let result = store
                .write(
                    MemoryScope::Run,
                    "run-sensitive",
                    "agent-a",
                    &entry("敏感样例", sample),
                    MemorySource::Tool,
                    MemoryTrust::Untrusted,
                )
                .await;
            assert!(result.is_err(), "敏感内容必须被拒绝：{sample}");
        }
    }

    #[tokio::test]
    async fn same_title_updates_instead_of_duplicating() {
        let store = store().await;
        let first = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "初始在 /home/user"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        let second = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "切换后位于 /opt/app"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert_eq!(first.id, second.id, "同标题必须更新同一条记忆");
        let listed = store.list(MemoryScope::Run, "run-2", 10).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].content.contains("/opt/app"));
    }

    #[tokio::test]
    async fn export_passes_schema_and_rejects_bad_payload() {
        let store = store().await;
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("范围限制", "禁止测试生产数据库"),
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .unwrap();
        let exported = store.export(MemoryScope::Engagement, "default").await.unwrap();
        validate_export(&exported).expect("正常导出应通过 schema 校验");

        let mut broken = exported.clone();
        broken["entries"][0]["scope"] = json!("galaxy");
        assert!(validate_export(&broken).is_err(), "非法 scope 必须被拒绝");
        let mut missing = exported;
        missing["entries"][0].as_object_mut().unwrap().remove("content");
        assert!(validate_export(&missing).is_err(), "缺字段必须被拒绝");
    }

    #[test]
    fn sensitive_detector_covers_common_shapes() {
        assert!(find_sensitive("password: 123456").is_some());
        assert!(find_sensitive("Bearer token abc").is_some());
        assert!(find_sensitive("-----BEGIN OPENSSH PRIVATE KEY-----").is_some());
        assert!(find_sensitive("ghp_abcdefghijklmnop").is_some());
        assert!(find_sensitive("目标主机开放 8080 端口").is_none());
    }
}
