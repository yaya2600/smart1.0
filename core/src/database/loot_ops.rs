//! 抓取结果的排序查询扩展。
//!
//! [`super::LootRepository::query_filtered`] 固定按主键倒序返回，
//! 但界面与作业中心还需要「按抓取时间」查看最新/最旧的条目。
//! 本模块在完全相同的过滤条件上叠加可控排序，避免复制过滤逻辑。

use sqlx::{QueryBuilder, SqlitePool};

use super::loot::{LootRow, append_loot_filters};
use super::{LootFilter, LootRecord, TeamserverError};

/// 「按主键倒序」时拼进 SQL 的排序片段。
///
/// 主键自增，等价于「入库时间倒序」，也是历史行为，保留为默认口径。
const ORDER_BY_ID_DESC: &str = "id DESC";

/// 「按抓取时间倒序」的排序片段。
///
/// 末尾追加主键倒序，是因为 `captured_at` 只精确到秒；
/// 同一秒内多条记录若只按时间排序，SQLite 不保证稳定顺序，
/// 分页时可能出现同一行重复或漏行。
const ORDER_BY_CAPTURED_DESC: &str = "captured_at DESC, id DESC";

/// 「按抓取时间正序」的排序片段，主键同样用于稳定同秒顺序。
const ORDER_BY_CAPTURED_ASC: &str = "captured_at ASC, id ASC";

/// 抓取结果列表支持的排序口径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LootOrder {
    /// 按数据库主键倒序：最新入库的条目排在最前（默认口径）。
    IdDesc,
    /// 按抓取时间倒序：抓取时间最新的条目排在最前。
    CapturedAtDesc,
    /// 按抓取时间正序：抓取时间最早的条目排在最前。
    CapturedAtAsc,
}

impl LootOrder {
    /// 解析前端/工具层传入的排序标识。
    ///
    /// 大小写与首尾空白都容错；无法识别时返回 `None`，
    /// 由调用方决定回退到默认值还是直接报参数错误。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "id_desc" => Some(Self::IdDesc),
            "captured_desc" => Some(Self::CapturedAtDesc),
            "captured_asc" => Some(Self::CapturedAtAsc),
            _ => None,
        }
    }

    /// 返回该口径对应的稳定排序片段（常量字符串，不拼接用户输入）。
    #[must_use]
    fn order_clause(self) -> &'static str {
        match self {
            Self::IdDesc => ORDER_BY_ID_DESC,
            Self::CapturedAtDesc => ORDER_BY_CAPTURED_DESC,
            Self::CapturedAtAsc => ORDER_BY_CAPTURED_ASC,
        }
    }
}

/// 按指定过滤条件、排序口径和分页窗口查询抓取结果。
///
/// 过滤逻辑直接复用 [`append_loot_filters`]，因此参数语义与原
/// `query_filtered` 保持一致；唯一区别是 `ORDER BY` 由 [`LootOrder`] 决定。
pub async fn query_ordered(
    pool: &SqlitePool,
    filter: &LootFilter,
    order: LootOrder,
    limit: i64,
    offset: i64,
) -> Result<Vec<LootRecord>, TeamserverError> {
    // 显式列出列名，避免迁移新增列后 `SELECT *` 与 `LootRow` 字段顺序脱节。
    let mut builder = QueryBuilder::new(
        "SELECT id, agent_id, kind, name, file_path, size_bytes, captured_at, data, \
         storage_path, metadata FROM ts_loot WHERE 1=1",
    );
    append_loot_filters(&mut builder, filter);
    builder.push(" ORDER BY ").push(order.order_clause());
    builder.push(" LIMIT ").push_bind(limit);
    builder.push(" OFFSET ").push_bind(offset);

    let rows = builder.build_query_as::<LootRow>().fetch_all(pool).await?;
    rows.into_iter().map(TryInto::try_into).collect()
}

#[cfg(test)]
mod tests {
    use red_cell_common::{AgentEncryptionInfo, AgentRecord};
    use serde_json::json;
    use zeroize::Zeroizing;

    use crate::database::Database;

    use super::{LootOrder, query_ordered};
    use crate::database::{LootFilter, LootRecord};

    /// 构造一条最小可用的 Agent 记录，仅用于满足 `ts_loot.agent_id` 外键。
    fn stub_agent(agent_id: u32) -> AgentRecord {
        AgentRecord {
            agent_id,
            active: true,
            reason: String::new(),
            note: String::new(),
            encryption: AgentEncryptionInfo {
                aes_key: Zeroizing::new(b"k".to_vec()),
                aes_iv: Zeroizing::new(b"i".to_vec()),
                monotonic_ctr: false,
            },
            hostname: String::new(),
            username: String::new(),
            domain_name: String::new(),
            external_ip: String::new(),
            internal_ip: String::new(),
            process_name: String::new(),
            process_path: String::new(),
            base_address: 0,
            process_pid: 0,
            process_tid: 0,
            process_ppid: 0,
            process_arch: String::new(),
            elevated: false,
            os_version: String::new(),
            os_build: 0,
            os_arch: String::new(),
            sleep_delay: 0,
            sleep_jitter: 0,
            kill_date: None,
            working_hours: None,
            first_call_in: String::new(),
            last_call_in: String::new(),
            archon_magic: None,
        }
    }

    /// 写入外键所需的 Agent 行。
    async fn seed_agents(db: &Database, ids: &[u32]) {
        for &id in ids {
            db.agents().create(&stub_agent(id)).await.expect("seed_agent");
        }
    }

    /// 构造一条抓取记录，`captured_at` 由调用方指定以便验证时间排序。
    fn loot_at(agent_id: u32, kind: &str, name: &str, captured_at: &str) -> LootRecord {
        LootRecord {
            id: None,
            agent_id,
            kind: kind.to_string(),
            name: name.to_string(),
            file_path: Some("/tmp/creds.txt".to_string()),
            size_bytes: Some(16),
            captured_at: captured_at.to_string(),
            data: None,
            storage_path: None,
            metadata: Some(json!({"operator": "admin", "command_line": "hashdump"})),
        }
    }

    #[test]
    fn loot_order_parse_accepts_known_tokens_and_rejects_unknown() {
        assert_eq!(LootOrder::parse("id_desc"), Some(LootOrder::IdDesc));
        assert_eq!(LootOrder::parse(" Captured_Desc "), Some(LootOrder::CapturedAtDesc));
        assert_eq!(LootOrder::parse("CAPTURED_ASC"), Some(LootOrder::CapturedAtAsc));
        assert_eq!(LootOrder::parse("captured"), None);
        assert_eq!(LootOrder::parse(""), None);
    }

    #[tokio::test]
    async fn query_ordered_sorts_by_capture_time_both_directions() {
        let db = Database::connect_in_memory().await.expect("db");
        seed_agents(&db, &[7]).await;
        let repo = db.loot();
        // 三条记录乱序插入，抓取时间分别为 12:00 / 11:00 / 13:00。
        repo.create(&loot_at(7, "hash", "middle", "2026-03-19T12:00:00Z")).await.expect("create");
        repo.create(&loot_at(7, "hash", "oldest", "2026-03-19T11:00:00Z")).await.expect("create");
        repo.create(&loot_at(7, "hash", "newest", "2026-03-19T13:00:00Z")).await.expect("create");

        let filter = LootFilter::default();
        let desc = query_ordered(db.pool(), &filter, LootOrder::CapturedAtDesc, 10, 0)
            .await
            .expect("desc");
        let desc_names: Vec<_> = desc.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(desc_names, vec!["newest", "middle", "oldest"]);

        let asc =
            query_ordered(db.pool(), &filter, LootOrder::CapturedAtAsc, 10, 0).await.expect("asc");
        let asc_names: Vec<_> = asc.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(asc_names, vec!["oldest", "middle", "newest"]);
    }

    #[tokio::test]
    async fn query_ordered_keeps_ids_descending_order() {
        let db = Database::connect_in_memory().await.expect("db");
        seed_agents(&db, &[1]).await;
        let repo = db.loot();
        let first = repo
            .create(&loot_at(1, "hash", "first", "2026-03-19T10:00:00Z"))
            .await
            .expect("create");
        let second = repo
            .create(&loot_at(1, "hash", "second", "2026-03-19T09:00:00Z"))
            .await
            .expect("create");

        let rows = query_ordered(db.pool(), &LootFilter::default(), LootOrder::IdDesc, 10, 0)
            .await
            .expect("query");
        // 主键倒序：后插入的 second 在前，与抓取时间无关。
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, Some(second));
        assert_eq!(rows[1].id, Some(first));
    }

    #[tokio::test]
    async fn query_ordered_applies_filters_before_sorting() {
        let db = Database::connect_in_memory().await.expect("db");
        seed_agents(&db, &[1, 2]).await;
        let repo = db.loot();
        repo.create(&loot_at(1, "hash", "h-old", "2026-03-19T08:00:00Z")).await.expect("create");
        repo.create(&loot_at(1, "hash", "h-new", "2026-03-19T18:00:00Z")).await.expect("create");
        repo.create(&loot_at(2, "hash", "other-agent", "2026-03-19T20:00:00Z"))
            .await
            .expect("create");
        repo.create(&loot_at(1, "ticket", "ticket-new", "2026-03-19T21:00:00Z"))
            .await
            .expect("create");

        let filter =
            LootFilter { kind_exact: Some("hash".into()), agent_id: Some(1), ..Default::default() };
        let rows = query_ordered(db.pool(), &filter, LootOrder::CapturedAtDesc, 10, 0)
            .await
            .expect("query");
        let names: Vec<_> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, vec!["h-new", "h-old"]);
    }

    #[tokio::test]
    async fn query_ordered_honors_limit_and_offset() {
        let db = Database::connect_in_memory().await.expect("db");
        seed_agents(&db, &[3]).await;
        let repo = db.loot();
        for (index, name) in ["a", "b", "c"].iter().enumerate() {
            let captured_at = format!("2026-03-19T1{index}:00:00Z");
            repo.create(&loot_at(3, "hash", name, &captured_at)).await.expect("create");
        }

        let page = query_ordered(db.pool(), &LootFilter::default(), LootOrder::CapturedAtAsc, 1, 1)
            .await
            .expect("page");
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].name, "b");
    }
}
