-- AI 长期知识库：沉淀从历史会话蒸馏出的事实、步骤、经验与环境信息。
-- 与 ts_ai_chat_sessions 同库，共用备份与迁移；session_id 保留来源便于追溯。
CREATE TABLE IF NOT EXISTS ts_ai_knowledge (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id  TEXT NOT NULL,
    kind        TEXT NOT NULL,
    title       TEXT NOT NULL,
    content     TEXT NOT NULL,
    tags        TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

-- 列表与淘汰都按更新时间倒序，建立对应索引避免全表排序。
CREATE INDEX IF NOT EXISTS idx_ts_ai_knowledge_updated_at
    ON ts_ai_knowledge(updated_at DESC);

-- 同一标题视为同一条知识：重复蒸馏时更新内容而不是无限追加。
CREATE UNIQUE INDEX IF NOT EXISTS idx_ts_ai_knowledge_title
    ON ts_ai_knowledge(title);
