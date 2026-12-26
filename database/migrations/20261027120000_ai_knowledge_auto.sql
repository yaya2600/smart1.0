-- 自动蒸馏（阶段 1）：记录条目来源与操作员，并用内容哈希做跨轮去重。
-- 旧数据没有这些列，默认值保证升级后仍按“人工确认”处理。
ALTER TABLE ts_ai_knowledge ADD COLUMN origin TEXT NOT NULL DEFAULT 'manual';
ALTER TABLE ts_ai_knowledge ADD COLUMN operator TEXT NOT NULL DEFAULT '';
ALTER TABLE ts_ai_knowledge ADD COLUMN content_hash TEXT NOT NULL DEFAULT '';

CREATE INDEX idx_ts_ai_knowledge_content_hash ON ts_ai_knowledge(content_hash);