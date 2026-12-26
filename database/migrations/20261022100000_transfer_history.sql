-- 文件传输历史：记录上传/下载任务的创建、进度与终态。
-- 为什么单独建表：下载产物已落在 ts_loot，但上传没有产物记录；
-- 且历史页需要按方向/状态分页查询，不能靠解析 agent_responses 文本。
CREATE TABLE ts_transfers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id INTEGER NOT NULL,
    direction TEXT NOT NULL,
    local_path TEXT NOT NULL DEFAULT '',
    remote_path TEXT NOT NULL,
    size_bytes INTEGER,
    transferred_bytes INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    error TEXT,
    task_id TEXT,
    operator TEXT,
    created_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE INDEX idx_ts_transfers_created ON ts_transfers(created_at DESC);
CREATE INDEX idx_ts_transfers_agent ON ts_transfers(agent_id, created_at DESC);
CREATE INDEX idx_ts_transfers_task ON ts_transfers(task_id);