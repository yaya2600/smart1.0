-- 回滚：先删凭据再删目标。
--
-- remote_targets.credential_ref 没有外键约束（两者生命周期由 Rust 层协调），
-- 因此删除顺序不影响执行；仍按“引用方先走”的直觉排列，方便人工核对。
DROP TABLE IF EXISTS remote_credentials;
DROP TABLE IF EXISTS remote_targets;