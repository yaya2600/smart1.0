-- 回滚 M5 记忆 schema 扩展 1/6：按相反顺序删除新增列与索引。
--
-- 回滚会丢失 kind / confidence / provenance / 软删除状态，仅用于升级失败时恢复可用状态。
DROP INDEX IF EXISTS idx_ts_ai_memory_deleted;
DROP INDEX IF EXISTS idx_ts_ai_memory_live;
ALTER TABLE ts_ai_memory DROP COLUMN last_hit_at;
ALTER TABLE ts_ai_memory DROP COLUMN deleted_at;
ALTER TABLE ts_ai_memory DROP COLUMN superseded_by;
ALTER TABLE ts_ai_memory DROP COLUMN source_run_id;
ALTER TABLE ts_ai_memory DROP COLUMN provenance;
ALTER TABLE ts_ai_memory DROP COLUMN confidence;
ALTER TABLE ts_ai_memory DROP COLUMN kind;