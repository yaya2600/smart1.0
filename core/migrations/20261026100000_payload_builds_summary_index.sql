-- 载荷构建列表在产物写入后变慢：ts_payload_builds 每一行内联数 MB 的 artifact BLOB，
-- 即使只读展示用的元数据，SQLite 也要扫过含 BLOB 的表页（实测 24 行耗时 1.5-4.7 秒）。
-- 覆盖索引把 list_summaries/get_summary 需要的列全部收进索引，查询变成索引扫描，
-- 不再触碰表页与 BLOB；顺序也由索引直接提供，省掉 TEMP B-TREE 排序。
CREATE INDEX IF NOT EXISTS idx_ts_payload_builds_summary
    ON ts_payload_builds(
        created_at DESC,
        id,
        status,
        name,
        arch,
        format,
        listener,
        agent_type,
        sleep_secs,
        size_bytes,
        error,
        export_name,
        updated_at
    );

-- 监听器配置变更会按 listener + status 批量把构建记录置为 stale，
-- 该索引避免逐行扫描整张含 BLOB 的表。
CREATE INDEX IF NOT EXISTS idx_ts_payload_builds_listener_status
    ON ts_payload_builds(listener, status);
