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

use super::time::now_ms;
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

    /// 校验会话归属操作员。
    ///
    /// 操作员名来自已认证身份，可能含中文；这里只拒绝空白和超长值，
    /// 因为空串会被当作迁移遗留的无主记录（见 20261028100000 迁移）。
    pub fn validate_operator(operator: &str) -> Result<(), String> {
        if operator.trim().is_empty() {
            return Err("会话归属操作员不能为空".to_owned());
        }
        if operator.len() > MAX_SESSION_ID_LEN {
            return Err(format!("操作员名超过 {MAX_SESSION_ID_LEN} 字节"));
        }
        Ok(())
    }

    /// 读取指定操作员的会话历史；没有记录、JSON 损坏或数据库暂时不可用时返回空表。
    ///
    /// 读取失败不应该阻断本轮对话：模型从空上下文开始，至少比整个 run
    /// 直接失败更有用。错误会写 warn 日志，便于从日志侧发现真实故障。
    pub async fn load(&self, operator: &str, session_id: &str) -> Vec<ChatMessage> {
        // 归属校验失败时按空上下文继续，但绝不放宽到“只按 session_id 查”。
        if let Err(reason) = Self::validate_operator(operator) {
            warn!(%reason, "拒绝读取无归属的会话历史");
            return Vec::new();
        }
        if let Err(reason) = Self::validate_session_id(session_id) {
            warn!(operator, session_id, %reason, "拒绝读取非法会话 ID");
            return Vec::new();
        }

        let row = match sqlx::query(
            "SELECT messages FROM ts_ai_chat_sessions WHERE operator = ? AND session_id = ?",
        )
        .bind(operator)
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
    pub async fn save(
        &self,
        operator: &str,
        session_id: &str,
        messages: &[ChatMessage],
    ) -> Result<(), String> {
        Self::validate_operator(operator)?;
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
            "INSERT INTO ts_ai_chat_sessions (operator, session_id, messages, updated_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(operator, session_id) DO UPDATE SET \
                 messages = excluded.messages, updated_at = excluded.updated_at",
        )
        .bind(operator)
        .bind(session_id)
        .bind(encoded)
        .bind(updated_at)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;

        // 只保留最近更新的 N 个会话；子查询先按时间排序，再删不在集合里的。
        // 复合主键下 session_id 可能重名，必须按 rowid 定位要保留的行。
        sqlx::query(
            "DELETE FROM ts_ai_chat_sessions WHERE rowid NOT IN ( \
                 SELECT rowid FROM ts_ai_chat_sessions \
                 ORDER BY updated_at DESC, rowid DESC LIMIT ? \
             )",
        )
        .bind(MAX_PERSISTED_SESSIONS)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;

        transaction.commit().await.map_err(|error| error.to_string())
    }

    /// 该 `session_id` 是否已被**其他**操作员占用。
    ///
    /// 用于拒绝“拿别人的会话 ID 续聊”：命中时既不读也不写对方历史，
    /// 直接返回无权限。查询失败按内部错误上报，避免静默降级。
    ///
    /// # Errors
    ///
    /// SQLite 查询失败时返回中文原因。
    pub async fn owned_by_other(&self, operator: &str, session_id: &str) -> Result<bool, String> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ts_ai_chat_sessions \
             WHERE session_id = ? AND operator <> ?",
        )
        .bind(session_id)
        .bind(operator)
        .fetch_one(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        Ok(count > 0)
    }
}

/// 按条数与字节数裁剪，返回可以安全落盘的副本。
///
/// 裁剪后首条不能是工具结果：`ToolResult` 离开对应的 assistant `ToolUse`
/// 后，下一轮回放历史会被上游判定为非法消息序列。条数裁剪与字节裁剪
/// 都必须经过 [`crate::ai::context_bridge`] 的同一条配对规则。
fn trim_for_storage(messages: &[ChatMessage]) -> Result<Vec<ChatMessage>, String> {
    let start = crate::ai::context_bridge::back_off_to_tool_boundary(
        messages,
        messages.len().saturating_sub(MAX_SESSION_MESSAGES),
    );
    let mut kept = messages[start..].to_vec();

    let mut encoded = serde_json::to_string(&kept).map_err(|error| error.to_string())?;
    // 字节裁剪只能跳转到下一个合法 User 起点；若已无更晚的合法起点，则停止继续删，
    // 绝不把单条孤立 ToolResult 或 Assistant 开头写进 SQLite。
    while encoded.len() > MAX_SESSION_BYTES && kept.len() > 1 {
        let next_valid = crate::ai::context_bridge::skip_orphan_tool_results(&kept, 1);
        if next_valid >= kept.len() {
            break;
        }
        kept.drain(..next_valid);
        encoded = serde_json::to_string(&kept).map_err(|error| error.to_string())?;
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::types::{ChatMessage, ChatRole, MessageBlock};
    use crate::database::Database;

    /// 构造一条只带工具调用的 assistant 消息，用于验证裁剪配对。
    fn assistant_tool_use(id: &str) -> ChatMessage {
        ChatMessage {
            role: ChatRole::Assistant,
            blocks: vec![MessageBlock::ToolUse {
                id: id.to_owned(),
                name: "agent_list".to_owned(),
                input: serde_json::json!({}),
            }],
        }
    }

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

        store.save("alice", "session-round-trip", &messages).await.expect("保存应成功");
        let loaded = store.load("alice", "session-round-trip").await;

        assert_eq!(loaded.len(), 2);
        assert!(
            matches!(loaded[0].blocks[0], MessageBlock::Text(ref text) if text == "列出所有 agent")
        );
    }

    #[tokio::test]
    async fn invalid_session_id_is_rejected() {
        let store = store().await;
        let messages = vec![ChatMessage::user_text("hi")];

        let error = store.save("alice", "bad/id", &messages).await.expect_err("非法 ID 必须失败");
        assert!(error.contains("会话 ID"));
        assert!(store.load("alice", "bad/id").await.is_empty());
    }

    #[tokio::test]
    async fn history_is_trimmed_to_message_limit() {
        let store = store().await;
        let messages: Vec<ChatMessage> = (0..(MAX_SESSION_MESSAGES + 5))
            .map(|index| ChatMessage::user_text(format!("第 {index} 条")))
            .collect();

        store.save("alice", "session-trim", &messages).await.expect("保存应成功");
        let loaded = store.load("alice", "session-trim").await;

        assert_eq!(loaded.len(), MAX_SESSION_MESSAGES);
        assert!(matches!(loaded[0].blocks[0], MessageBlock::Text(ref text) if text == "第 5 条"));
    }

    /// 条数裁剪不能切出孤立工具结果，也不能以 Assistant 开头（Anthropic 会报 400）。
    ///
    /// 构造长度为 `MAX_SESSION_MESSAGES + 2` 的历史，让裸切边界正好落在
    /// tool_result 上；断言边界回退到该轮的 User 起点。
    #[tokio::test]
    async fn history_trim_never_starts_with_orphan_tool_result() {
        let mut messages = vec![
            ChatMessage::user_text("旧提问"),
            assistant_tool_use("call-1"),
            ChatMessage::tool_result("call-1", "结果", false),
        ];
        for index in 0..(MAX_SESSION_MESSAGES - 1) {
            messages.push(ChatMessage::user_text(format!("后续 {index}")));
        }
        assert_eq!(messages.len(), MAX_SESSION_MESSAGES + 2);

        let trimmed = trim_for_storage(&messages).expect("裁剪应成功");

        assert!(
            crate::ai::context_bridge::is_valid_history_start(&trimmed[0]),
            "边界必须回退到普通 User 起点，不能留下孤立工具结果或 Assistant 开头"
        );
    }

    /// 仅剩单轮超大「User + ToolUse + ToolResult」时，字节裁剪绝不能把历史裁成单条孤立 ToolResult。
    #[tokio::test]
    async fn byte_trim_never_reduces_single_tool_turn_to_orphan_result() {
        let messages = vec![
            ChatMessage::user_text("x".repeat(MAX_SESSION_BYTES)),
            assistant_tool_use("call-9"),
            ChatMessage::tool_result("call-9", "结果", false),
        ];

        let trimmed = trim_for_storage(&messages).expect("裁剪应成功");
        assert_eq!(trimmed.len(), 3, "无更晚合法 User 边界时应保留完整轮次而非切出孤立 ToolResult");
        assert!(crate::ai::context_bridge::is_valid_history_start(&trimmed[0]));
    }

    /// 字节裁剪丢掉工具调用后，必须连带丢掉它的结果。
    #[tokio::test]
    async fn byte_trim_drops_orphan_tool_result_together() {
        let messages = vec![
            assistant_tool_use("call-1"),
            ChatMessage::tool_result("call-1", "结果", false),
            ChatMessage::user_text("x".repeat(MAX_SESSION_BYTES)),
            ChatMessage::user_text("最新"),
        ];

        let trimmed = trim_for_storage(&messages).expect("裁剪应成功");

        assert!(!trimmed.is_empty(), "至少要保留最新一条");
        assert!(
            !matches!(trimmed[0].blocks[0], MessageBlock::ToolResult { .. }),
            "工具调用被丢掉后，结果不能单独留下"
        );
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

        store.save("alice", "session-bytes", &messages).await.expect("保存应成功");
        let loaded = store.load("alice", "session-bytes").await;

        assert!(loaded.len() < 3, "超过字节上限时必须丢掉最旧消息");
    }

    /// 跨操作员隔离：同一 session_id 既读不到，也覆盖不了对方的历史。
    #[tokio::test]
    async fn other_operator_cannot_read_or_overwrite_history() {
        let store = store().await;
        let alice_messages = vec![ChatMessage::user_text("alice 的机密上下文")];
        store.save("alice", "shared-session", &alice_messages).await.expect("保存应成功");

        assert!(
            store.load("bob", "shared-session").await.is_empty(),
            "bob 用同一 ID 读取时必须拿到空历史"
        );
        assert!(store.owned_by_other("bob", "shared-session").await.expect("查询应成功"));

        let bob_messages = vec![ChatMessage::user_text("bob 自己的内容")];
        store.save("bob", "shared-session", &bob_messages).await.expect("保存应成功");

        let alice = store.load("alice", "shared-session").await;
        assert_eq!(alice.len(), 1);
        assert!(matches!(
            alice[0].blocks[0],
            MessageBlock::Text(ref text) if text == "alice 的机密上下文"
        ));
        // 复合主键允许同一 ID 在两人名下各存一行；上面的断言已证明互不影响。
    }

    /// 空操作员等于“无主”，必须拒绝写入，避免和迁移遗留行混在一起。
    #[tokio::test]
    async fn empty_operator_is_rejected() {
        let store = store().await;
        let messages = vec![ChatMessage::user_text("hi")];
        let error = store.save("  ", "session-x", &messages).await.expect_err("必须失败");
        assert!(error.contains("操作员"));
        assert!(store.load("", "session-x").await.is_empty());
    }
}
