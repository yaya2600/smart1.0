-- AI run 持久化（M3 `.18`）。
--
-- 目标：进程重启后仍能读到运行状态、事件与待确认动作；状态机与事件环
-- 依赖这里的主键和序号做去重、补拉与幂等。
CREATE TABLE IF NOT EXISTS ts_ai_runs (
    run_id          TEXT PRIMARY KEY,           -- run 唯一 ID（UUID）
    operator        TEXT NOT NULL,              -- 发起操作员
    session_id      TEXT NOT NULL,              -- 会话 ID，用于续聊与历史关联
    instruction     TEXT NOT NULL,              -- 原始自然语言指令
    provider        TEXT NOT NULL,              -- 供应商 ID（profile 里的 Providers[].Id）
    model           TEXT NOT NULL,              -- 实际使用的模型名
    status          TEXT NOT NULL,              -- 状态机取值：queued/running/awaiting_approval/suspended/completed/failed/cancelled
    output          TEXT NOT NULL DEFAULT '',   -- 最终文本，未结束时为空串
    error           TEXT,                       -- 失败原因，未失败时为 NULL
    stop_reason     TEXT,                       -- 停止原因编码，运行中为 NULL
    created_at_ms   INTEGER NOT NULL,           -- 创建时间（Unix 毫秒）
    updated_at_ms   INTEGER NOT NULL,           -- 最近更新时间（Unix 毫秒）
    heartbeat_at_ms INTEGER NOT NULL            -- 心跳时间（Unix 毫秒），崩溃恢复判定用
);

-- 非终态扫描：启动时把未结束的 run 标成 suspended。
CREATE INDEX IF NOT EXISTS idx_ts_ai_runs_active
    ON ts_ai_runs (status, updated_at_ms);

-- 按操作员列出历史 run（界面侧边栏用）。
CREATE INDEX IF NOT EXISTS idx_ts_ai_runs_operator
    ON ts_ai_runs (operator, created_at_ms DESC);

-- run 事件：seq 由服务端单调分配，主键保证重放不会写出重复行。
CREATE TABLE IF NOT EXISTS ts_ai_run_events (
    run_id    TEXT NOT NULL,                    -- 所属 run
    seq       INTEGER NOT NULL,                 -- 单调递增序号，SSE Last-Event-ID 依据
    body_json TEXT NOT NULL,                    -- RunEventBody 的 JSON 编码
    PRIMARY KEY (run_id, seq)
);

-- 待确认批次：一次模型回复里的多个危险动作合并成一行。
CREATE TABLE IF NOT EXISTS ts_ai_pending (
    run_id          TEXT PRIMARY KEY,           -- 所属 run
    token           TEXT NOT NULL,              -- 一次性批量确认令牌
    calls_json      TEXT NOT NULL,              -- 批次内各调用的工具名/参数/摘要
    risk            TEXT NOT NULL,              -- 风险等级编码
    expires_at_secs INTEGER NOT NULL            -- 过期时间（Unix 秒）
);