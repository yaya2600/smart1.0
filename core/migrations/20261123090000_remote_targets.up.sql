-- 远程目标簿与凭据保险箱（M1）。
--
-- 表名不带 teamserver 时代的 `ts_` 前缀：这是 v2 新增的本地领域数据，
-- 直接用领域名词更易读；`remote_targets` 与 `remote_credentials` 在库内唯一。
-- 凭据按约定只存密文，`credential_ref` 是两者之间唯一的不透明指针。
--
-- 时间列统一 Unix 毫秒（UTC）：界面要按“最近使用”排序，秒级粒度不够。

CREATE TABLE IF NOT EXISTS remote_targets (
    -- 自增主键，前端增删改查的句柄。
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    -- 协议取值：'ssh' 或 'rdp'，由 Rust 侧 RemoteProtocol 映射。
    protocol       TEXT NOT NULL,
    -- 目标主机（域名或 IP 原文，不做解析与规范化）。
    host           TEXT NOT NULL,
    -- 目标端口（1..=65535）。
    port           INTEGER NOT NULL,
    -- 登录用户名；允许空串，界面可稍后再填。
    username       TEXT NOT NULL DEFAULT '',
    -- 展示标题；允许空串，前端回落到 username@host。
    title          TEXT NOT NULL DEFAULT '',
    -- 凭据保险箱里的引用；NULL 表示尚未保存密码。
    credential_ref TEXT,
    -- 创建时刻（Unix 毫秒）。
    created_at_ms  INTEGER NOT NULL,
    -- 最近一次修改时刻（Unix 毫秒）。
    updated_at_ms  INTEGER NOT NULL,
    -- 最近一次成功使用时刻（Unix 毫秒）；NULL 表示从未用过。
    last_used_at_ms INTEGER
);

-- 界面按协议分组、同协议内按主机查找；端口进索引便于“同一主机多端口”排序。
CREATE INDEX IF NOT EXISTS idx_remote_targets_protocol_host_port
    ON remote_targets(protocol, host, port);

CREATE TABLE IF NOT EXISTS remote_credentials (
    -- 32 字符小写十六进制随机引用，由 Rust 侧生成。
    credential_ref TEXT PRIMARY KEY,
    -- base64(nonce12 || AES-256-GCM 密文 || tag16)，密钥来自 ts_settings.db.master_key。
    ciphertext     TEXT NOT NULL,
    -- 写入时刻（Unix 毫秒），便于排查凭据来源。
    created_at_ms  INTEGER NOT NULL
);