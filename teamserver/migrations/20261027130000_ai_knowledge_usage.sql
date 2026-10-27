-- 知识引用统计（阶段 2）：记录条目被注入 AI 上下文的次数与最近时间。
-- 置信度不落库：由来源（人工/自动）与引用次数实时推导，避免把启发式当成事实。
ALTER TABLE ts_ai_knowledge ADD COLUMN hit_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE ts_ai_knowledge ADD COLUMN last_hit_at INTEGER NOT NULL DEFAULT 0;
