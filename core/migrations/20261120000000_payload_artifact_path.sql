-- 载荷产物改为落盘存储：数据库只留路径与 SHA-256，不再内联整块 BLOB。
--
-- 为什么保留旧 artifact 列而不删除：SQLite 的 DROP COLUMN 对含索引/约束的旧表
-- 不稳，且旧库还需要兼容读取。新构建一律只写 artifact_path；
-- 旧库里的 BLOB 由 scripts/db-slim 一次性搬到磁盘后置 NULL，再 VACUUM 回收空间。
ALTER TABLE ts_payload_builds ADD COLUMN artifact_path TEXT;
ALTER TABLE ts_payload_builds ADD COLUMN artifact_sha256 TEXT;