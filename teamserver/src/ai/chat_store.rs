//! AI 会话历史的 SQLite 持久化。
//!
//! 参照 `ultraworkers/claw-code` 的按会话存档思路：一个 `session_id` 对应
//! 一份独立的历史，重启后按同一 ID 读回。区别是这里落在 teamserver 已有的
//! SQLite 里，跟审计、agent 数据共用同一套备份与迁移，不额外维护目录。
//!
//! 存储前做三层裁剪，避免长期运行把库撑大：
//! 1. 只保留最近 [`MAX_SESSION_MESSAGES`] 条消息；
//! 2. 序列化后超过 [`MAX_SESSION_BYTES`] 时从最旧的开始丢；
//! 3. 全库最多保留 [`MAX_PERSISTED_SESSIONS`] 个会话，按更新时间淘汰。

use sqlx::Row;
use sqlx::SqlitePool;
use tracing::warn;

use super::confirm::now_ms;
use super::types::ChatMessage;

/// 单个会话保留的消息条数，与内存表保持一致。
pub const MAX_SESSION_MESSAGES: usize = 40;
/// 单个会话序列化后的字节上限（256 KiB）。
///
/// 工具结果可能包含大段命令输出，只按条数裁剪不足以限制体积。
pub const MAX_SESSION_BYTES: usize = 256 * 1024;
/// 全库保留的会话数；超出后淘汰最久未更新的。
pub const MAX_PERSISTED_SESSIONS: i64 = 100;
/// 会话 ID 最大长度；master 生成的是 UUID 或 `session-<时间戳>-<随机数>`。
const MAX_SESSION_ID_LEN: usize = 128;

/// 会话历史的读写入口；内部只持有连接池，可安全跨任务克隆。
#[derive(Debug, Clone)]
pub struct ChatSessionStore {
    /// teamserver 的共享 SQLite 连接池。
    pool: SqlitePool,
}

impl ChatSessionStore {
    /// 用现有连接池构造；迁移由 [`crate::database::Database`] 统一执行。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 校验会话 ID 字符集与长度。
    ///
    /// 只允许 ASCII 字母、数字、下划线和连字符：这些字符无需转义，
    /// 也避免把换行、路径分隔符之类的输入带进日志和 SQL 参数。
    pub fn validate_session_id(session_id: &str) -> Result<(), String> {
        if session_id.is_empty() {
            return Err("会话 ID 不能为空".to_owned());
        }
        if session_id.len() > MAX_SESSION_ID_LEN {
            return Err(format!("会话 ID 超过 {MAX_SESSION_ID_LEN} 字节"));
        }
        if !session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err("会话 ID 只能包含字母、数字、下划线和连字符".to_owned());
        }
        Ok(())
    }

    /// 读取会话历史；没有记录、JSON 损坏或数据库暂时不可用时返回空表。
    ///
    /// 读取失败不应该阻断本轮对话：模型从空上下文开始，至少比整个 run
    /// 直接失败更有用。错误会写 warn 日志，便于从日志侧发现真实故障。
    pub async fn load(&self, session_id: &str) -> Vec<ChatMessage> {
        if let Err(reason) = Self::validate_session_id(session_id) {
            warn!(session_id, %reason, "拒绝读取非法会话 ID");
            return Vec::new();
        }

        let row = match sqlx::query("SELECT messages FROM ts_ai_chat_sessions WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await
        {
            Ok(row) => row,
            Err(error) => {
                warn!(session_id, %error, "读取 AI 会话历史失败，按空上下文继续");
                return Vec::new();
            }
        };
        let Some(row) = row else {
            return Vec::new();
        };

        let raw: String = match row.try_get("messages") {
            Ok(raw) => raw,
            Err(error) => {
                warn!(session_id, %error, "AI 会话历史字段类型异常");
                return Vec::new();
            }
        };
        match serde_json::from_str(&raw) {
            Ok(messages) => messages,
            Err(error) => {
                warn!(session_id, %error, "AI 会话历史 JSON 损坏，按空上下文继续");
                Vec::new()
            }
        }
    }

    /// 保存会话历史；调用方把失败当告警处理，不回滚已完成的 run。
    ///
    /// # Errors
    ///
    /// 会话 ID 非法、序列化失败或 SQLite 写入失败时返回中文原因。
    pub async fn save(&self, session_id: &str, messages: &[ChatMessage]) -> Result<(), String> {
        Self::validate_session_id(session_id)?;
        if messages.is_empty() {
            return Ok(());
        }

        let kept = trim_for_storage(messages)?;
        // upsert：同一会话反复追加时只保留一行，updated_at 用于淘汰。
        let updated_at = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let encoded = serde_json::to_string(&kept).map_err(|error| error.to_string())?;

        let mut transaction = self.pool.begin().await.map_err(|error| error.to_string())?;
        sqlx::query(
            "INSERT INTO ts_ai_chat_sessions (session_id, messages, updated_at) \
             VALUES (?, ?, ?) \
             ON CONFLICT(session_id) DO UPDATE SET \
                 messages = excluded.messages, updated_at = excluded.updated_at",
        )
        .bind(session_id)
        .bind(encoded)
        .bind(updated_at)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;

        // 只保留最近更新的 N 个会话；子查询先按时间排序，再删不在集合里的。
        sqlx::query(
            "DELETE FROM ts_ai_chat_sessions WHERE session_id NOT IN ( \
                 SELECT session_id FROM ts_ai_chat_sessions \
                 ORDER BY updated_at DESC, session_id DESC LIMIT ? \
             )",
        )
        .bind(MAX_PERSISTED_SESSIONS)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;

        transaction.commit().await.map_err(|error| error.to_string())
    }
}

/// 按条数与字节数裁剪，返回可以安全落盘的副本。
fn trim_for_storage(messages: &[ChatMessage]) -> Result<Vec<ChatMessage>, String> {
    let start = messages.len().saturating_sub(MAX_SESSION_MESSAGES);
    let mut kept = messages[start..].to_vec();

    let mut encoded = serde_json::to_string(&kept).map_err(|error| error.to_string())?;
    // 至少保留最新一条：单条消息本身超限时也没有更早的可丢项。
    while encoded.len() > MAX_SESSION_BYTES && kept.len() > 1 {
        kept.remove(0);
        encoded = serde_json::to_string(&kept).map_err(|error| error.to_string())?;
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::types::{ChatMessage, MessageBlock};
    use crate::database::Database;

    async fn store() -> ChatSessionStore {
        let database = Database::connect_in_memory().await.expect("内存数据库应可用");
        ChatSessionStore::new(database.pool().clone())
    }

    #[tokio::test]
    async fn save_then_load_round_trip() {
        let store = store().await;
        let messages = vec![
            ChatMessage::user_text("列出所有 agent"),
            ChatMessage::assistant_text("当前有 2 个 agent"),
        ];

        store.save("session-round-trip", &messages).await.expect("保存应成功");
        let loaded = store.load("session-round-trip").await;

        assert_eq!(loaded.len(), 2);
        assert!(
            matches!(loaded[0].blocks[0], MessageBlock::Text(ref text) if text == "列出所有 agent")
        );
    }

    #[tokio::test]
    async fn invalid_session_id_is_rejected() {
        let store = store().await;
        let messages = vec![ChatMessage::user_text("hi")];

        let error = store.save("bad/id", &messages).await.expect_err("非法 ID 必须失败");
        assert!(error.contains("会话 ID"));
        assert!(store.load("bad/id").await.is_empty());
    }

    #[tokio::test]
    async fn history_is_trimmed_to_message_limit() {
        let store = store().await;
        let messages: Vec<ChatMessage> = (0..(MAX_SESSION_MESSAGES + 5))
            .map(|index| ChatMessage::user_text(format!("第 {index} 条")))
            .collect();

        store.save("session-trim", &messages).await.expect("保存应成功");
        let loaded = store.load("session-trim").await;

        assert_eq!(loaded.len(), MAX_SESSION_MESSAGES);
        assert!(matches!(loaded[0].blocks[0], MessageBlock::Text(ref text) if text == "第 5 条"));
    }

    #[tokio::test]
    async fn oversized_history_is_cut_by_bytes() {
        let store = store().await;
        let big = "x".repeat(MAX_SESSION_BYTES);
        let messages = vec![
            ChatMessage::user_text("最旧"),
            ChatMessage::user_text(big),
            ChatMessage::user_text("最新"),
        ];

        store.save("session-bytes", &messages).await.expect("保存应成功");
        let loaded = store.load("session-bytes").await;

        assert!(loaded.len() < 3, "超过字节上限时必须丢掉最旧消息");
    }
}
