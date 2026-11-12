-- AI 记忆容量归档（`3ogsx`）：新增归档时间列，容量淘汰从物理删除改为软归档。
--
-- 与 `deleted_at` 区分：`deleted_at` 是人为软删除、30 天内可恢复；
-- `archived_at` 是容量压力下的自然淘汰，长留在库里供 `history` 回查。
-- 只加列不改旧列，旧行由 DEFAULT 0 补齐，升级与回滚都不需要重写数据。
ALTER TABLE ts_ai_memory ADD COLUMN archived_at INTEGER NOT NULL DEFAULT 0;  -- 容量归档时间（Unix 毫秒）；0 表示未归档

-- 活条目查询统一带 `archived_at = 0`，把归档过滤条件放进索引前缀。
CREATE INDEX IF NOT EXISTS idx_ts_ai_memory_archived
    ON ts_ai_memory(scope, scope_key, archived_at);
