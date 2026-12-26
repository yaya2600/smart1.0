-- 通用键值设置表：保存界面里配置的 AI 供应商、密钥与数据库主密钥。
--
-- 按用户明确要求，所有值一律明文：AI 供应商 JSON、默认供应商、
-- ai.secret.<provider_id> 的 API key，以及 db.master_key（64 位十六进制）。
-- 拿到 .sqlite 文件即可读走全部配置与密钥，这是刻意选择，不是漏加密。
-- 界面只显示密钥末四位，日志禁止打印完整值。

CREATE TABLE IF NOT EXISTS ts_settings (
    -- 设置键名，例如 ai.providers_json、ai.secret.deepseek、db.master_key。
    key        TEXT PRIMARY KEY NOT NULL,
    -- 键值；JSON、明文 API key 或 64 位十六进制主密钥。
    value      TEXT NOT NULL,
    -- 最后写入时间（Unix 秒），便于排查配置何时被改。
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);