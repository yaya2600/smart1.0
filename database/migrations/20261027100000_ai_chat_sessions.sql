-- AI 对话会话持久化：一个会话一行，消息数组整体存 JSON。
--
-- 之前会话历史只放在 AiRuntime 的 HashMap 里，teamserver 重启后模型上下文
-- 从零开始，而 master 界面仍有历史，导致“看得见但 AI 不记得”。这里按
-- session_id 落库，重启后按同一 ID 读回，行为对齐 claw-code 的按会话存档。
CREATE TABLE IF NOT EXISTS ts_ai_chat_sessions (
    session_id TEXT PRIMARY KEY NOT NULL,
    messages   TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

-- 清理旧会话时按更新时间倒序取前 N 个；没有索引会全表排序。
CREATE INDEX IF NOT EXISTS idx_ts_ai_chat_sessions_updated_at
    ON ts_ai_chat_sessions(updated_at DESC);
