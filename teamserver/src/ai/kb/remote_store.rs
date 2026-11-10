//! 目标主机文件索引的落库层（`docs/AI-KNOWLEDGE-PLAN.md` §6）。
//!
//! [`super::remote`] 只做纯计算：解析 `dir` 回包、增量比对、容量截断；本模块
//! 负责把那份增量计划真正写进知识库（`knowledge.db`），并把来源登记成
//! `kind = remote-fs`、`source_id = remote-fs:<agent_id>`。
//!
//! 三条硬约束：
//! - **默认关闭**：`config.enabled` 为假时一行都不写，也不建来源（§6 AC1）；
//! - **只写元数据**：`kb_document` 只记录路径、大小、修改时间与元数据指纹，
//!   绝不写 `kb_chunk` / `kb_symbol`，更不缓存文件内容；内容抓取必须由操作员
//!   对候选显式发起 `file_download` 并走既有审批（§6 AC3）；
//! - **截断可见**：被条目上限截断的轮次把 `kb_source.revision` 标成
//!   [`REMOTE_REVISION_INCOMPLETE`]，让检索侧知道「这份索引不完整」。
//!
//! 精度说明：`dir` 回包的字节数是 1000 进制两位小数、修改时间到分钟，因此
//! 落库的 `content_hash` 是**元数据指纹**而不是内容哈希；只有下载实际内容后
//! 才能最终确认文件是否真的变了。这里不做任何补偿性猜测。

use super::index::{KNOWLEDGE_STATUS_READY, sha256_hex, unix_now};
use super::remote::{
    REMOTE_SOURCE_KIND, RemoteEntry, RemoteIndexConfig, RemoteScanPlan, remote_namespace,
};
use super::schema::KnowledgeError;
use super::store::KnowledgeStore;

/// 被条目上限截断时写进 `kb_source.revision` 的标记值。
///
/// 不复用 `status`（只有 `idle/indexing/ready/failed` 四态）的原因：截断只是
/// 「索引不完整」，不是失败，改状态会让状态机读者误判成索引中断。
pub const REMOTE_REVISION_INCOMPLETE: &str = "incomplete";
/// 远端来源一律按「仅本地」登记：列表不上传、也不外发做嵌入。
const REMOTE_SOURCE_LOCAL_ONLY: i64 = 1;
/// 一分钟的秒数。
const SECONDS_PER_MINUTE: i64 = 60;
/// 一小时的秒数。
const SECONDS_PER_HOUR: i64 = 3_600;
/// 一天的秒数。
const SECONDS_PER_DAY: i64 = 86_400;
/// `YYYY-MM-DDTHH:MM` 的固定字符数（与 `remote::canonical_modified` 对齐）。
const REMOTE_MODIFIED_TEXT_LEN: usize = 16;
/// 年份在 `YYYY-MM-DDTHH:MM` 中的字节区间起点。
const YEAR_RANGE: std::ops::Range<usize> = 0..4;
/// 月份在 `YYYY-MM-DDTHH:MM` 中的字节区间。
const MONTH_RANGE: std::ops::Range<usize> = 5..7;
/// 日期在 `YYYY-MM-DDTHH:MM` 中的字节区间。
const DAY_RANGE: std::ops::Range<usize> = 8..10;
/// 小时在 `YYYY-MM-DDTHH:MM` 中的字节区间。
const HOUR_RANGE: std::ops::Range<usize> = 11..13;
/// 分钟在 `YYYY-MM-DDTHH:MM` 中的字节区间。
const MINUTE_RANGE: std::ops::Range<usize> = 14..16;
/// 分隔符位置：`YYYY-MM-DDTHH:MM` 的两个 `-`、一个 `T`、一个 `:`。
const DASH_YEAR_POSITION: usize = 4;
/// 月份与日期之间的分隔符位置。
const DASH_MONTH_POSITION: usize = 7;
/// 日期与时间之间的分隔符位置。
const TIME_SEPARATOR_POSITION: usize = 10;
/// 小时与分钟之间的分隔符位置。
const COLON_POSITION: usize = 13;
/// 一年的月数。
const MONTHS_PER_YEAR: i64 = 12;
/// 一天的小时数。
const HOURS_PER_DAY: i64 = 24;
/// 一小时的分钟数。
const MINUTES_PER_HOUR: i64 = 60;
/// 平年的天数。
const DAYS_PER_COMMON_YEAR: i64 = 365;
/// 闰年周期的年数（四年一闰）。
const YEARS_PER_LEAP_CYCLE: i64 = 4;
/// 世纪年数（百年不闰）。
const YEARS_PER_CENTURY: i64 = 100;
/// 纪元年数（四百年再闰）。
const YEARS_PER_ERA: i64 = 400;
/// 一个 400 年纪元的总天数。
const DAYS_PER_ERA: i64 = 146_097;
/// 公元 0 年 3 月 1 日到 1970-01-01 的天数偏移（Howard Hinnant 公式常数）。
const UNIX_EPOCH_DAY_OFFSET: i64 = 719_468;
/// 月份位移系数：把 3 月起的月份映射成 0..11 的线性日序。
const MONTH_INDEX_SCALE: i64 = 153;
/// 月份位移的取整补偿，保证 3 月 1 日落在日序 0。
const MONTH_INDEX_ROUNDING: i64 = 2;
/// 月份位移的除数。
const MONTH_INDEX_DIVISOR: i64 = 5;

/// 一次落库的结果；只描述写库动作，不包含任何文件内容。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoteStoreSummary {
    /// 本次写入的来源命名空间；关闭时也会回填，便于调用方打日志。
    pub source_id: String,
    /// 实际写入（新增 + 更新）的文档行数。
    pub documents_written: usize,
    /// 实际删除的文档行数；计划里列出但库里本来就没有的不计。
    pub documents_deleted: usize,
    /// 本轮是否因条目上限被截断；截断时来源 `revision` 为 `incomplete`。
    pub truncated: bool,
}

/// 把一份远端增量计划写进知识库。
///
/// 顺序固定：校验开关 → 单事务 upsert 来源 → upsert 文档 → 按路径删文档 →
/// 提交。任一步失败整体回滚，旧索引在提交前保持可见。
///
/// 关闭状态直接返回空摘要且**不打开事务**：默认关闭时连 `kb_source` 都不建，
/// 避免「只是读了一次配置」就留下远端主机痕迹。
pub async fn store_remote_listing(
    store: &KnowledgeStore,
    agent_id: &str,
    plan: &RemoteScanPlan,
    config: &RemoteIndexConfig,
) -> Result<RemoteStoreSummary, KnowledgeError> {
    let source_id = remote_namespace(agent_id);
    let mut summary = RemoteStoreSummary {
        source_id: source_id.clone(),
        truncated: plan.truncated,
        ..Default::default()
    };
    if !config.enabled || !plan.enabled {
        return Ok(summary);
    }

    let indexed_at = unix_now();
    let revision = if plan.truncated { Some(REMOTE_REVISION_INCOMPLETE) } else { None };
    let mut tx = store.pool().begin().await?;

    // 来源行的开关、容量和「上次索引时间」每轮刷新；`kind` 只在首次插入时写，
    // 之后不覆盖，避免手工纠正过的来源类型被自动流程改回去。
    sqlx::query(
        "INSERT INTO kb_source (id, kind, root, revision, indexed_at, status, local_only) \
         VALUES (?, ?, NULL, ?, ?, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET \
         revision = excluded.revision, \
         indexed_at = excluded.indexed_at, \
         status = excluded.status",
    )
    .bind(&source_id)
    .bind(REMOTE_SOURCE_KIND)
    .bind(revision)
    .bind(indexed_at)
    .bind(KNOWLEDGE_STATUS_READY)
    .bind(REMOTE_SOURCE_LOCAL_ONLY)
    .execute(&mut *tx)
    .await?;

    // 新增与更新走同一条 upsert：两者在库里都表现为「这一行必须是最新元数据」。
    for entry in plan.added.iter().chain(plan.updated.iter()) {
        let content_hash = remote_metadata_hash(entry);
        // 修改时间解析失败时回退「本轮索引时间」：宁可让新鲜度偏新，也不要
        // 因为一个格式怪异的目录项丢掉整条记录。
        let mtime = entry.modified.as_deref().and_then(civil_to_unix_seconds).unwrap_or(indexed_at);
        let title = remote_entry_title(&entry.path);
        sqlx::query(
            "INSERT INTO kb_document \
             (id, source_id, path, lang, content_hash, mtime, bytes, title) \
             VALUES (?, ?, ?, NULL, ?, ?, ?, ?) \
             ON CONFLICT(source_id, path) DO UPDATE SET \
             lang = excluded.lang, \
             content_hash = excluded.content_hash, \
             mtime = excluded.mtime, \
             bytes = excluded.bytes, \
             title = excluded.title",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&source_id)
        .bind(&entry.path)
        .bind(&content_hash)
        .bind(mtime)
        .bind(entry.bytes as i64)
        .bind(title)
        .execute(&mut *tx)
        .await?;
        summary.documents_written += 1;
    }

    // 删除按完整条目集判定（见 `plan_remote_changes`），被截断掉的条目不会
    // 出现在 `deleted` 里，因此这里可以直接按路径删。
    for path in &plan.deleted {
        let removed = sqlx::query("DELETE FROM kb_document WHERE source_id = ? AND path = ?")
            .bind(&source_id)
            .bind(path)
            .execute(&mut *tx)
            .await?;
        summary.documents_deleted += removed.rows_affected() as usize;
    }

    tx.commit().await?;
    tracing::info!(
        agent_id = agent_id,
        source_id = %summary.source_id,
        written = summary.documents_written,
        deleted = summary.documents_deleted,
        truncated = summary.truncated,
        "目标主机文件索引已落库"
    );
    Ok(summary)
}

/// 计算一个条目的**元数据指纹**；同一份元数据永远得到同一个哈希。
///
/// 刻意不掺入时间戳或随机数：增量判定只看「元数据有没有变」，掺入易变值会
/// 让每次比较都被判成「变了」，把增量索引退化成全量重写。
fn remote_metadata_hash(entry: &RemoteEntry) -> String {
    let material = format!(
        "{}|{}|{}|{}",
        entry.path,
        entry.is_dir,
        entry.bytes,
        entry.modified.as_deref().unwrap_or("-")
    );
    sha256_hex(material.as_bytes())
}

/// 取路径最后一段作为文档标题；根路径或全分隔符路径返回 `None`。
fn remote_entry_title(path: &str) -> Option<String> {
    path.trim_end_matches(['/', '\\'])
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())
        .map(str::to_owned)
}

/// 把 agent 上报的 `YYYY-MM-DDTHH:MM`（本地时区、分钟粒度）转成 Unix 秒。
///
/// 解析失败返回 `None`，调用方回退到本轮索引时间。这里不做时区换算：agent
/// 给的就是目标主机的本地时间，索引只需要一个可比较的单调值，跨时区换算
/// 反而会引入环境依赖。
///
/// 为什么手写而不用 `time` crate：`time` 只开了 `formatting` / `macros`，
/// `Rfc3339` 解析还要求时区偏移，与这里的格式不匹配；为 16 个字符专门打开
/// `parsing` 特性会触发整仓重编译，不划算。
fn civil_to_unix_seconds(text: &str) -> Option<i64> {
    if text.len() != REMOTE_MODIFIED_TEXT_LEN {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes[DASH_YEAR_POSITION] != b'-'
        || bytes[DASH_MONTH_POSITION] != b'-'
        || bytes[TIME_SEPARATOR_POSITION] != b'T'
        || bytes[COLON_POSITION] != b':'
    {
        return None;
    }
    let year: i64 = text.get(YEAR_RANGE)?.parse().ok()?;
    let month: i64 = text.get(MONTH_RANGE)?.parse().ok()?;
    let day: i64 = text.get(DAY_RANGE)?.parse().ok()?;
    let hour: i64 = text.get(HOUR_RANGE)?.parse().ok()?;
    let minute: i64 = text.get(MINUTE_RANGE)?.parse().ok()?;
    if !(1..=MONTHS_PER_YEAR).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    if !(0..HOURS_PER_DAY).contains(&hour) || !(0..MINUTES_PER_HOUR).contains(&minute) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * SECONDS_PER_DAY + hour * SECONDS_PER_HOUR + minute * SECONDS_PER_MINUTE)
}

/// 指定年月的天数；月份越界返回 0（调用方按非法值处理）。
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// 公历闰年判定：四年一闰、百年不闰、四百年再闰。
fn is_leap_year(year: i64) -> bool {
    (year % YEARS_PER_LEAP_CYCLE == 0 && year % YEARS_PER_CENTURY != 0) || year % YEARS_PER_ERA == 0
}

/// 公历日期转「1970-01-01 起的天数」，Howard Hinnant 的 `days_from_civil`。
///
/// 全部用整数运算：没有时区、没有浮点，1970 年之前的日期同样适用（返回负数），
/// 目标主机时钟漂移不会导致溢出。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // 把 1、2 月挪到上一年的年末，让闰日落在「一年」的最后，简化分段。
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    // 以 400 年为一个纪元；负数年份向负无穷取整，保证 `year_of_era` 落在 [0,399]。
    let era =
        (if adjusted_year >= 0 { adjusted_year } else { adjusted_year - (YEARS_PER_ERA - 1) })
            / YEARS_PER_ERA;
    let year_of_era = adjusted_year - era * YEARS_PER_ERA;
    // 3 月为 0，…，次年 2 月为 11。
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year =
        (MONTH_INDEX_SCALE * shifted_month + MONTH_INDEX_ROUNDING) / MONTH_INDEX_DIVISOR + day - 1;
    let day_of_era = year_of_era * DAYS_PER_COMMON_YEAR + year_of_era / YEARS_PER_LEAP_CYCLE
        - year_of_era / YEARS_PER_CENTURY
        + day_of_year;
    era * DAYS_PER_ERA + day_of_era - UNIX_EPOCH_DAY_OFFSET
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::remote::plan_remote_changes;
    use super::*;

    /// 打开一个临时知识库；每个测试用独立目录，互不影响。
    async fn open_store(dir: &tempfile::TempDir) -> KnowledgeStore {
        KnowledgeStore::open(dir.path().join("knowledge.db")).await.expect("打开临时知识库")
    }

    /// 造一个远端条目；测试只关心元数据，路径写法与 agent 回包一致。
    fn entry(path: &str, bytes: u64, modified: &str) -> RemoteEntry {
        RemoteEntry {
            path: path.to_owned(),
            is_dir: false,
            bytes,
            modified: Some(modified.to_owned()),
        }
    }

    /// 统计表行数；表名只来自测试内部常量，不拼接外部输入。
    async fn count_rows(store: &KnowledgeStore, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(store.pool())
            .await
            .expect("统计行数")
    }

    /// 按首轮口径生成增量计划：上一轮为空，全部算新增。
    fn first_scan(entries: &[RemoteEntry]) -> RemoteScanPlan {
        plan_remote_changes(
            &BTreeMap::new(),
            entries,
            &RemoteIndexConfig::enabled_with_limit(1_000),
        )
    }

    #[tokio::test]
    async fn disabled_config_writes_nothing() {
        let dir = tempfile::tempdir().expect("临时目录");
        let store = open_store(&dir).await;
        let plan = first_scan(&[entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04")]);

        let summary = store_remote_listing(&store, "agent-1", &plan, &RemoteIndexConfig::default())
            .await
            .expect("关闭状态下落库应成功");

        assert_eq!(summary.source_id, "remote-fs:agent-1");
        assert_eq!(summary.documents_written, 0);
        assert_eq!(count_rows(&store, "kb_source").await, 0);
        assert_eq!(count_rows(&store, "kb_document").await, 0);
    }

    #[tokio::test]
    async fn enabled_writes_source_and_documents() {
        let dir = tempfile::tempdir().expect("临时目录");
        let store = open_store(&dir).await;
        let plan = first_scan(&[
            entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04"),
            entry(r"C:\tmp\b.log", 34, "2024-01-02T03:05"),
        ]);

        let summary = store_remote_listing(
            &store,
            "agent-1",
            &plan,
            &RemoteIndexConfig::enabled_with_limit(100),
        )
        .await
        .expect("开启状态下落库应成功");

        assert_eq!(summary.documents_written, 2);
        assert!(!summary.truncated);

        let (kind, status, revision): (String, String, Option<String>) =
            sqlx::query_as("SELECT kind, status, revision FROM kb_source WHERE id = ?")
                .bind("remote-fs:agent-1")
                .fetch_one(store.pool())
                .await
                .expect("来源行");
        assert_eq!(kind, REMOTE_SOURCE_KIND);
        assert_eq!(status, KNOWLEDGE_STATUS_READY);
        assert_eq!(revision, None);

        let (path, title, bytes, mtime): (String, Option<String>, i64, i64) = sqlx::query_as(
            "SELECT path, title, bytes, mtime FROM kb_document \
             WHERE source_id = ? ORDER BY path LIMIT 1",
        )
        .bind("remote-fs:agent-1")
        .fetch_one(store.pool())
        .await
        .expect("文档行");
        assert_eq!(path, r"C:\tmp\a.txt");
        assert_eq!(title.as_deref(), Some("a.txt"));
        assert_eq!(bytes, 12);
        // 2024-01-02T03:04 按 UTC 解释 = 1_704_164_640。
        assert_eq!(mtime, 1_704_164_640);
        // 只记元数据：不应产生任何切片或符号行。
        assert_eq!(count_rows(&store, "kb_chunk").await, 0);
        assert_eq!(count_rows(&store, "kb_symbol").await, 0);
    }

    #[tokio::test]
    async fn repeated_write_is_idempotent() {
        let dir = tempfile::tempdir().expect("临时目录");
        let store = open_store(&dir).await;
        let config = RemoteIndexConfig::enabled_with_limit(100);
        let plan = first_scan(&[
            entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04"),
            entry(r"C:\tmp\b.log", 34, "2024-01-02T03:05"),
        ]);

        store_remote_listing(&store, "agent-1", &plan, &config).await.expect("首轮落库");
        store_remote_listing(&store, "agent-1", &plan, &config).await.expect("重复落库");

        // `(source_id, path)` 唯一约束 + upsert：重复写不会留下重复行。
        assert_eq!(count_rows(&store, "kb_document").await, 2);
        assert_eq!(count_rows(&store, "kb_source").await, 1);
    }

    #[tokio::test]
    async fn deleted_paths_are_removed() {
        let dir = tempfile::tempdir().expect("临时目录");
        let store = open_store(&dir).await;
        let config = RemoteIndexConfig::enabled_with_limit(100);
        let first = first_scan(&[
            entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04"),
            entry(r"C:\tmp\b.log", 34, "2024-01-02T03:05"),
        ]);
        store_remote_listing(&store, "agent-1", &first, &config).await.expect("首轮落库");

        let second = RemoteScanPlan {
            enabled: true,
            observed_entries: 1,
            deleted: vec![r"C:\tmp\b.log".to_owned()],
            ..RemoteScanPlan::default()
        };
        let summary =
            store_remote_listing(&store, "agent-1", &second, &config).await.expect("删除落库");

        assert_eq!(summary.documents_deleted, 1);
        assert_eq!(count_rows(&store, "kb_document").await, 1);
    }

    #[tokio::test]
    async fn truncated_scan_marks_revision_incomplete() {
        let dir = tempfile::tempdir().expect("临时目录");
        let store = open_store(&dir).await;
        let plan = RemoteScanPlan {
            enabled: true,
            observed_entries: 5,
            added: vec![entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04")],
            truncated: true,
            depth_cut_at: Some(1),
            ..RemoteScanPlan::default()
        };

        store_remote_listing(&store, "agent-1", &plan, &RemoteIndexConfig::enabled_with_limit(1))
            .await
            .expect("截断落库");

        let revision: Option<String> =
            sqlx::query_scalar("SELECT revision FROM kb_source WHERE id = ?")
                .bind("remote-fs:agent-1")
                .fetch_one(store.pool())
                .await
                .expect("来源行");
        assert_eq!(revision.as_deref(), Some(REMOTE_REVISION_INCOMPLETE));
    }

    #[test]
    fn metadata_hash_is_deterministic() {
        let first = entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04");
        let second = entry(r"C:\tmp\a.txt", 12, "2024-01-02T03:04");
        assert_eq!(remote_metadata_hash(&first), remote_metadata_hash(&second));
        assert_eq!(remote_metadata_hash(&first).len(), 64);

        let changed = entry(r"C:\tmp\a.txt", 13, "2024-01-02T03:04");
        assert_ne!(remote_metadata_hash(&first), remote_metadata_hash(&changed));
    }

    #[test]
    fn civil_to_unix_seconds_handles_boundaries() {
        assert_eq!(civil_to_unix_seconds("1970-01-01T00:00"), Some(0));
        assert_eq!(civil_to_unix_seconds("2000-01-01T00:00"), Some(946_684_800));
        assert_eq!(civil_to_unix_seconds("2024-02-29T00:00"), Some(1_709_164_800));
        // 12:34 = 12 * 3600 + 34 * 60 = 45_240 秒。
        assert_eq!(
            civil_to_unix_seconds("2024-02-29T12:34").unwrap()
                - civil_to_unix_seconds("2024-02-29T00:00").unwrap(),
            45_240
        );
        // 非闰年的 2 月 29 日、越界月份、错误分隔符、带秒的格式都必须拒绝。
        assert_eq!(civil_to_unix_seconds("2023-02-29T00:00"), None);
        assert_eq!(civil_to_unix_seconds("2024-13-01T00:00"), None);
        assert_eq!(civil_to_unix_seconds("2024-01-02 03:04"), None);
        assert_eq!(civil_to_unix_seconds("2024-01-02T03:04:05"), None);
    }

    #[test]
    fn entry_title_uses_last_path_segment() {
        assert_eq!(remote_entry_title(r"C:\tmp\a.txt").as_deref(), Some("a.txt"));
        assert_eq!(remote_entry_title("/var/log").as_deref(), Some("log"));
        assert_eq!(remote_entry_title("/var/log/").as_deref(), Some("log"));
        assert_eq!(remote_entry_title("/"), None);
        assert_eq!(remote_entry_title(""), None);
    }
}
