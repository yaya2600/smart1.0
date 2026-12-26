-- AI 记忆存储（M4 `.26`）：按作用域隔离的短期/长期记忆，供 run 内连续操作与跨会话复用。
--
-- 作用域三档：
--   run        —— 只在当前 run 生命周期内有效，run 结束即清理；
--   agent      —— 按 agent_id 隔离，默认 30 天过期；
--   engagement —— 整个交战/项目共享，v1 固定 scope_key='default'，手动清理。
--
-- 写入按 (scope, scope_key, title) 去重更新，避免模型反复写同一条造成膨胀。
CREATE TABLE IF NOT EXISTS ts_ai_memory (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    scope       TEXT NOT NULL,                 -- run / agent / engagement
    scope_key   TEXT NOT NULL,                 -- run_id / agent_id / 'default'
    agent_id    TEXT NOT NULL DEFAULT '',      -- 归属 agent（engagement 作用域可为空）
    title       TEXT NOT NULL,                 -- 记忆标题，同作用域内唯一
    content     TEXT NOT NULL,                 -- 记忆正文（纯文本）
    source      TEXT NOT NULL,                 -- tool / user / skill，标明写入来源
    trust       TEXT NOT NULL,                 -- trusted / untrusted，决定是否可直接采信
    created_at  INTEGER NOT NULL,              -- 首次写入时间（Unix 毫秒）
    updated_at  INTEGER NOT NULL,              -- 最近更新时间（Unix 毫秒）
    expires_at  INTEGER NOT NULL DEFAULT 0     -- 过期时间（Unix 毫秒），0 表示不过期
);

-- 检索按作用域 + 更新时间倒序，建复合索引避免全表扫描与额外排序。
CREATE INDEX IF NOT EXISTS idx_ts_ai_memory_scope
    ON ts_ai_memory(scope, scope_key, updated_at DESC);

-- 定期清理过期记忆时按过期时间扫描。
CREATE INDEX IF NOT EXISTS idx_ts_ai_memory_expires
    ON ts_ai_memory(expires_at);
