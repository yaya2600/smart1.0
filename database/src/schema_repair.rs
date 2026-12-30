//! 启动期补齐「可能被外部工具提前加过」的列。
//!
//! 为什么不写成 sqlx 迁移：迁移是「按版本号记一次、之后不再执行」，
//! 一旦旧库里的列已经被外部工具（例如 `scripts/db_slim.py` 或在 SQLite 命令行
//! 手工 ALTER）加过，却没有写进 `_sqlx_migrations`，迁移重跑就会报
//! `duplicate column name: xxx`，直接把整个程序挡在启动阶段。
//!
//! 因此「只为补列」的增量改动不再进迁移表，统一放在这里：
//! 先查 `PRAGMA table_info`，缺列才 `ALTER TABLE ... ADD COLUMN`，天然幂等。
//! 新增列时把条目加进 [`REQUIRED_COLUMNS`] 即可；建表、改约束等结构性变更仍走迁移。

use sqlx::{Row, SqlitePool};
use tracing::{debug, info};

/// 一条「必须存在」的列：表名、列名、列定义。
///
/// 三个字段都来自代码常量，不拼接外部输入，因此 `format!` 出来的 SQL 没有注入面。
struct RequiredColumn {
    /// 目标表名（SQLite 里的正式表名）。
    table: &'static str,
    /// 列名。
    column: &'static str,
    /// 列的类型与约束（直接拼在 `ADD COLUMN` 后面）。
    definition: &'static str,
}

/// 载荷构建表：产物改为落盘后新增的两列。
const PAYLOAD_BUILDS_TABLE: &str = "ts_payload_builds";

/// AI run 事件表：保留策略需要按写入时间裁剪，时间列后补。
const AI_RUN_EVENTS_TABLE: &str = "ts_ai_run_events";

/// 会话表：持久化安装状态（逗号分隔标准化方式列表）后补列。
const AGENTS_TABLE: &str = "ts_agents";

/// 产物在磁盘上的相对路径；`NULL` 表示该行没有可用产物。
const ARTIFACT_PATH_COLUMN: &str = "artifact_path";

/// 产物文件的 SHA-256 十六进制摘要，用于下载完整性校验。
const ARTIFACT_SHA256_COLUMN: &str = "artifact_sha256";

/// 事件写入时刻（Unix 毫秒）；老数据为 0，表示“时间未知”，不参与按天清理。
const AI_RUN_EVENT_CREATED_AT_COLUMN: &str = "created_at_ms";

/// Agent 已安装的持久化方式列表（逗号分隔 slug，如 `service,run_key`）；空串表示未记录。
const AGENTS_PERSISTENCE_COLUMN: &str = "persistence";

/// 全部必须存在的列。
///
/// 顺序无所谓：每一列都独立检查，互不依赖。
const REQUIRED_COLUMNS: &[RequiredColumn] = &[
    RequiredColumn {
        table: PAYLOAD_BUILDS_TABLE,
        column: ARTIFACT_PATH_COLUMN,
        definition: "TEXT",
    },
    RequiredColumn {
        table: PAYLOAD_BUILDS_TABLE,
        column: ARTIFACT_SHA256_COLUMN,
        definition: "TEXT",
    },
    RequiredColumn {
        table: AI_RUN_EVENTS_TABLE,
        column: AI_RUN_EVENT_CREATED_AT_COLUMN,
        definition: "INTEGER NOT NULL DEFAULT 0",
    },
    RequiredColumn {
        table: AGENTS_TABLE,
        column: AGENTS_PERSISTENCE_COLUMN,
        definition: "TEXT NOT NULL DEFAULT ''",
    },
];

/// 一条「必须存在」的索引：所属表名 + 索引名 + 建索引语句。
///
/// 索引依赖的列可能同样由本函数补齐，所以不能写进迁移（迁移先跑，
/// 列还不存在时建索引会直接报错）。建索引前先确认表存在，`IF NOT EXISTS` 保证重复启动无副作用。
struct RequiredIndex {
    /// 目标表名；表尚未建立时跳过建索引，避免旧库/空库报错。
    table: &'static str,
    /// 索引名，仅用于日志。
    name: &'static str,
    /// 建索引语句，必须自带 `IF NOT EXISTS`。
    sql: &'static str,
}

/// 全部必须存在的索引。
const REQUIRED_INDEXES: &[RequiredIndex] = &[RequiredIndex {
    table: AI_RUN_EVENTS_TABLE,
    name: "idx_ts_ai_run_events_created",
    sql: "CREATE INDEX IF NOT EXISTS idx_ts_ai_run_events_created \
          ON ts_ai_run_events (created_at_ms)",
}];

/// 逐列确认存在，缺什么补什么；已有列一律不动。
///
/// 必须在迁移跑完之后调用：建表由迁移负责，本函数只处理「表在、列可能缺」的情况。
pub(crate) async fn run(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    for required in REQUIRED_COLUMNS {
        let existing = column_names(pool, required.table).await?;
        if existing.is_empty() {
            // 查询不到任何列说明表还不存在：建表交给迁移，这里不越权。
            debug!(table = required.table, "表尚不存在，跳过补列");
            continue;
        }
        if existing.iter().any(|name| name == required.column) {
            continue;
        }

        let sql = format!(
            "ALTER TABLE {} ADD COLUMN {} {}",
            required.table, required.column, required.definition
        );
        sqlx::query(&sql).execute(pool).await?;
        info!(table = required.table, column = required.column, "补齐缺失列");
    }
    for required in REQUIRED_INDEXES {
        if column_names(pool, required.table).await?.is_empty() {
            debug!(table = required.table, index = required.name, "表尚不存在，跳过建索引");
            continue;
        }
        sqlx::query(required.sql).execute(pool).await?;
        debug!(index = required.name, "确认索引存在");
    }
    Ok(())
}

/// 读取某张表的列名；表不存在时返回空列表。
async fn column_names(pool: &SqlitePool, table: &str) -> Result<Vec<String>, sqlx::Error> {
    let pragma = format!("PRAGMA table_info({table})");
    let rows = sqlx::query(&pragma).fetch_all(pool).await?;
    let mut names = Vec::with_capacity(rows.len());
    for row in rows {
        // PRAGMA table_info 的第二列固定是列名（cid | name | type | notnull | dflt_value | pk）。
        names.push(row.try_get::<String, _>("name")?);
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    /// 空库跑完迁移后两列都应存在，重复跑不报错（幂等）。
    #[tokio::test]
    async fn repair_is_idempotent_on_migrated_database() {
        let database = Database::connect_in_memory().await.expect("内存库应能打开");

        run(database.pool()).await.expect("第一次补列应成功");
        run(database.pool()).await.expect("第二次补列应成功（幂等）");

        let columns =
            column_names(database.pool(), PAYLOAD_BUILDS_TABLE).await.expect("读列名应成功");
        assert!(columns.iter().any(|name| name == ARTIFACT_PATH_COLUMN));
        assert!(columns.iter().any(|name| name == ARTIFACT_SHA256_COLUMN));
    }

    /// 模拟「列被外部工具加过、迁移记录却缺失」的旧库：删掉列后补列应能恢复。
    #[tokio::test]
    async fn repair_restores_dropped_column() {
        let database = Database::connect_in_memory().await.expect("内存库应能打开");
        sqlx::query("ALTER TABLE ts_payload_builds DROP COLUMN artifact_sha256")
            .execute(database.pool())
            .await
            .expect("删列应成功");

        run(database.pool()).await.expect("补列应成功");

        let columns =
            column_names(database.pool(), PAYLOAD_BUILDS_TABLE).await.expect("读列名应成功");
        assert!(columns.iter().any(|name| name == ARTIFACT_SHA256_COLUMN));
    }

    /// 目标表尚不存在时（例如未建表的空库），建索引步骤必须跳过而不是报错。
    #[tokio::test]
    async fn repair_skips_index_when_target_table_is_absent() {
        let pool = SqlitePool::connect("sqlite::memory:").await.expect("空内存库应能打开");
        run(&pool).await.expect("缺表时建索引必须安全跳过");
    }
}
