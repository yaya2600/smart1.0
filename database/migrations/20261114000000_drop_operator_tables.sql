-- P2-3c：单机单用户改造，RBAC / 多操作员 / 登录 / agent 分组 / listener 访问控制全部删除。
-- 历史迁移保持原样以维持 sqlx 校验和，只在最新迁移里清理遗留表。
-- 外键依赖倒序删除：先删引用方，再删被引用方。
DROP TABLE IF EXISTS ts_listener_allowed_operators;
DROP TABLE IF EXISTS ts_operator_group_access;
DROP TABLE IF EXISTS ts_agent_group_members;
DROP TABLE IF EXISTS ts_agent_groups;
DROP TABLE IF EXISTS ts_runtime_operators;
