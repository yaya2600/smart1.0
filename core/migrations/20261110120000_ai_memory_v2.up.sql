-- AI 记忆 schema 扩展（M5 `wtn5s.35` 拆分 1/6）：类型、置信度、来源证据与软删除。
--
-- 只加列不改旧列，M4 的 (scope, scope_key, title) 唯一更新语义保持可用；
-- 旧行由 DEFAULT 值补齐，因此升级与回滚都不需要重写数据。
ALTER TABLE ts_ai_memory ADD COLUMN kind TEXT NOT NULL DEFAULT 'fact';          -- fact / preference / procedure / outcome
ALTER TABLE ts_ai_memory ADD COLUMN confidence REAL NOT NULL DEFAULT 0.5;       -- 置信度 0..1，影响检索排序
ALTER TABLE ts_ai_memory ADD COLUMN provenance TEXT NOT NULL DEFAULT '';        -- 证据 id 或人工记录说明
ALTER TABLE ts_ai_memory ADD COLUMN source_run_id TEXT NOT NULL DEFAULT '';     -- 产生该记忆的 run id
ALTER TABLE ts_ai_memory ADD COLUMN superseded_by INTEGER;                      -- 被哪条新记忆取代；NULL 表示当前有效
ALTER TABLE ts_ai_memory ADD COLUMN deleted_at INTEGER NOT NULL DEFAULT 0;      -- 软删除时间（Unix 毫秒）；0 表示未删除
ALTER TABLE ts_ai_memory ADD COLUMN last_hit_at INTEGER NOT NULL DEFAULT 0;     -- 最近一次被检索命中的时间；0 表示从未命中

-- 检索默认过滤软删除与已被取代的条目，把过滤条件放进索引前缀。
CREATE INDEX IF NOT EXISTS idx_ts_ai_memory_live
    ON ts_ai_memory(scope, scope_key, deleted_at, superseded_by);

-- 清理墓碑时按删除时间扫描。
CREATE INDEX IF NOT EXISTS idx_ts_ai_memory_deleted
    ON ts_ai_memory(deleted_at);