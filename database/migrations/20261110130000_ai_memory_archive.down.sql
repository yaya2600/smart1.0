-- 回滚容量归档（`3ogsx`）：删除归档索引与归档时间列。
--
-- 回滚后已归档条目会重新出现在列表与检索中，仅用于升级失败时恢复可用状态。
DROP INDEX IF EXISTS idx_ts_ai_memory_archived;
ALTER TABLE ts_ai_memory DROP COLUMN archived_at;
