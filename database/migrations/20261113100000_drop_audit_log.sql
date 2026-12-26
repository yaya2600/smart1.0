-- D32：审计层整体移除（D29），这里删除遗留的审计表。
-- 历史迁移保持原样以维持 sqlx 校验和，只在最新迁移里清理。
DROP TABLE IF EXISTS ts_audit_log;
