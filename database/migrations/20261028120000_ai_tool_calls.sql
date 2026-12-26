-- 工具调用幂等表（M3 `.20`）。
--
-- 每次写工具执行前先占位，执行后回填结果；进程崩溃后未回填的行表示
-- “可能已发出但未确认”，恢复时标记 unknown，必须人工复核后才能重试。
CREATE TABLE IF NOT EXISTS ts_ai_tool_calls (
    run_id        TEXT NOT NULL,              -- 所属 run（UUID）
    call_id       TEXT NOT NULL,              -- 模型给出的调用 ID
    operator      TEXT NOT NULL,              -- 发起操作员，审计与鉴权用
    tool          TEXT NOT NULL,              -- 工具名
    args_hash     TEXT NOT NULL,              -- 参数规范化后的 SHA-256，防止同 ID 换参数复用结果
    status        TEXT NOT NULL,              -- pending/running/completed/failed/unknown/abandoned
    result_json   TEXT,                       -- 成功结果（MCP content JSON），复用时不重跑工具
    error_json    TEXT,                       -- 失败结果（code/message）
    started_at_ms INTEGER NOT NULL,           -- 占位时间（Unix 毫秒）
    finished_at_ms INTEGER,                   -- 完成时间；NULL 表示未回填
    PRIMARY KEY (run_id, call_id)
);

-- 启动扫描：找出未回填的调用。
CREATE INDEX IF NOT EXISTS idx_ts_ai_tool_calls_status
    ON ts_ai_tool_calls (status, started_at_ms);