-- AI 会话历史按操作员隔离。
--
-- 旧表只有 session_id 主键：猜到别人的 session_id 就能读走历史、取走蒸馏摘要，
-- 甚至用同一个 ID 覆盖别人的记录。改成 (operator, session_id) 复合主键后，
-- 不同操作员即使复用相同 ID 也各自独立；所有读写都带 operator 条件。
--
-- SQLite 不能直接修改主键，只能重建表。旧记录没有归属信息，迁移后记为 ''
-- （无人认领），任何操作员都读不到，等价于安全地丢弃。

CREATE TABLE ts_ai_chat_sessions_v2 (
    operator   TEXT NOT NULL,
    session_id TEXT NOT NULL,
    messages   TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (operator, session_id)
);

INSERT INTO ts_ai_chat_sessions_v2 (operator, session_id, messages, updated_at)
    SELECT '', session_id, messages, updated_at FROM ts_ai_chat_sessions;

DROP TABLE ts_ai_chat_sessions;

ALTER TABLE ts_ai_chat_sessions_v2 RENAME TO ts_ai_chat_sessions;

-- 清理旧会话时按更新时间倒序取前 N 个；没有索引会全表排序。
CREATE INDEX IF NOT EXISTS idx_ts_ai_chat_sessions_updated_at
    ON ts_ai_chat_sessions(updated_at DESC);