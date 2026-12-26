//! 长期记忆存储、打分排序、容量归档与导入导出单测。

use super::*;
use smartlink_database::Database;

async fn store() -> MemoryStore {
    let database = Database::connect_in_memory().await.expect("内存数据库应可用");
    MemoryStore::new(database.pool().clone())
}

fn entry(title: &str, content: &str) -> NewMemory {
    NewMemory { title: title.to_owned(), content: content.to_owned(), ..Default::default() }
}

/// 直接批量造活条目，绕开写入校验，用来构造容量归档场景。
///
/// 调用方只控制标题、置信度、最近命中时间三列，其余列取固定值，
/// 保证测试观察到的差异只来自归档排序本身。
async fn seed_rows(store: &MemoryStore, rows: &[(String, f64, i64)]) {
    // 单批插入行数：15 列 × 500 行远低于 SQLite 的绑定参数上限。
    const CHUNK_ROWS: usize = 500;
    for chunk in rows.chunks(CHUNK_ROWS) {
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "INSERT INTO ts_ai_memory \
             (scope, scope_key, agent_id, title, content, source, trust, kind, \
              confidence, provenance, source_run_id, created_at, updated_at, \
              expires_at, last_hit_at) ",
        );
        builder.push_values(chunk, |mut row, (title, confidence, last_hit_at)| {
            row.push_bind("engagement")
                .push_bind("default")
                .push_bind("")
                .push_bind(title.as_str())
                .push_bind("容量归档测试正文")
                .push_bind("tool")
                .push_bind("untrusted")
                .push_bind("fact")
                .push_bind(*confidence)
                .push_bind("")
                .push_bind("")
                // 造数时间固定，排序只受命中时间与置信度影响。
                .push_bind(1_i64)
                .push_bind(2_i64)
                .push_bind(0_i64)
                .push_bind(*last_hit_at);
        });
        builder.build().execute(&store.pool).await.expect("批量造数应成功");
    }
}

#[tokio::test]
async fn scopes_are_isolated() {
    let store = store().await;
    store
        .write(
            MemoryScope::Run,
            "run-1",
            "agent-a",
            &entry("临时端口", "目标主机开放 8080 端口"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("run 作用域写入应成功");
    store
        .write(
            MemoryScope::Agent,
            "agent-a",
            "agent-a",
            &entry("主机版本", "目标主机是 Ubuntu 24.04"),
            MemorySource::Tool,
            MemoryTrust::Trusted,
        )
        .await
        .expect("agent 作用域写入应成功");
    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("项目范围", "本次交战只测试 10.0.0.0/24"),
            MemorySource::User,
            MemoryTrust::Trusted,
        )
        .await
        .expect("engagement 作用域写入应成功");

    let run_hits =
        store.search(MemoryScope::Run, "run-1", "端口", 10).await.expect("run 检索应成功");
    assert_eq!(run_hits.len(), 1, "run 作用域只能看到自己的记忆");
    assert!(run_hits[0].content.contains("8080"));

    let agent_hits =
        store.search(MemoryScope::Agent, "agent-a", "端口", 10).await.expect("agent 检索应成功");
    assert!(agent_hits.is_empty(), "agent 作用域不应看到 run 记忆");

    let engagement_hits = store
        .search(MemoryScope::Engagement, "default", "交战", 10)
        .await
        .expect("engagement 检索应成功");
    assert_eq!(engagement_hits.len(), 1);
}

/// 旧知识表迁移必须幂等：同样两条数据跑两次，第二次不能再写。
#[tokio::test]
async fn import_legacy_knowledge_is_idempotent() {
    let store = store().await;
    // 旧表有 title 唯一索引，两条的标题必须不同，否则造数就撞约束。
    for (kind, title, content) in [
        ("procedure", "重启服务", "systemctl restart nginx 后监听恢复"),
        ("environment", "目标主机", "10.10.10.7 运行 Ubuntu 22.04"),
    ] {
        sqlx::query(
            "INSERT INTO ts_ai_knowledge \
             (session_id, kind, title, content, created_at, updated_at) \
             VALUES ('legacy', ?, ?, ?, 1, 2)",
        )
        .bind(kind)
        .bind(title)
        .bind(content)
        .execute(&store.pool)
        .await
        .expect("旧知识表造数应成功");
    }

    assert_eq!(store.import_legacy_knowledge().await.expect("首次迁移"), 2);
    assert_eq!(store.import_legacy_knowledge().await.expect("重复迁移"), 0);

    let rows = sqlx::query(
        "SELECT title, kind, source, trust FROM ts_ai_memory \
         WHERE scope = 'global' AND scope_key = 'default' AND deleted_at = 0",
    )
    .fetch_all(&store.pool)
    .await
    .expect("回查迁移结果应成功");
    assert_eq!(rows.len(), 2, "重复迁移不能产生重复行");
    for row in rows {
        let title: String = row.try_get("title").expect("标题列");
        let kind: String = row.try_get("kind").expect("类型列");
        let source: String = row.try_get("source").expect("来源列");
        let trust: String = row.try_get("trust").expect("信任列");
        assert_eq!(source, "distill", "迁移来源必须标成蒸馏");
        assert_eq!(trust, "untrusted", "历史内容一律按不可信落库");
        // procedure 语义一一对应照搬，其余类型（这里是 environment）统一归 fact。
        let expected_kind = if title == "重启服务" { "procedure" } else { "fact" };
        assert_eq!(kind, expected_kind, "类型映射必须符合约定");
    }
}

/// 按标题遗忘要真的把条目从检索结果里拿掉，重复遗忘返回「没有」。
#[tokio::test]
async fn forget_by_title_soft_deletes() {
    let store = store().await;
    store
        .write(
            MemoryScope::Agent,
            "agent-f",
            "agent-f",
            &entry("旧标题", "旧标题下的正文结论"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("写入应成功");

    let forgotten = store
        .forget_by_title(MemoryScope::Agent, "agent-f", "旧标题")
        .await
        .expect("遗忘不应报错")
        .expect("应命中一条记忆");
    assert_eq!(forgotten.title, "旧标题");
    assert!(
        store.search(MemoryScope::Agent, "agent-f", "旧标题", 10).await.unwrap().is_empty(),
        "软删后检索必须看不到"
    );
    assert!(
        store
            .forget_by_title(MemoryScope::Agent, "agent-f", "旧标题")
            .await
            .expect("重复遗忘不应报错")
            .is_none(),
        "已删除的标题再忘一次应返回 None"
    );
}
#[tokio::test]
async fn delete_removes_from_search() {
    let store = store().await;
    let written = store
        .write(
            MemoryScope::Agent,
            "agent-b",
            "agent-b",
            &entry("服务账号", "发现一个普通服务账号 svc_web"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("写入应成功");

    assert_eq!(store.search(MemoryScope::Agent, "agent-b", "服务账号", 10).await.unwrap().len(), 1);
    assert!(store.delete(MemoryScope::Agent, "agent-b", written.id).await.unwrap());
    assert!(
        store.search(MemoryScope::Agent, "agent-b", "服务账号", 10).await.unwrap().is_empty(),
        "删除后检索必须为空"
    );
    // 跨作用域删除必须无效。
    let other = store
        .write(
            MemoryScope::Agent,
            "agent-b",
            "agent-b",
            &entry("端口备注", "22 端口只允许跳板访问"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert!(!store.delete(MemoryScope::Run, "run-x", other.id).await.unwrap());
}

#[tokio::test]
async fn sensitive_content_is_rejected() {
    let store = store().await;
    let samples = [
        "登录口令 password=Hunter2",
        "Authorization: Bearer abcdef123456",
        "-----BEGIN RSA PRIVATE KEY-----",
        "云厂商密钥 AKIAIOSFODNN7EXAMPLE",
        "平台令牌 sk-live-1234567890",
    ];
    for sample in samples {
        let result = store
            .write(
                MemoryScope::Run,
                "run-sensitive",
                "agent-a",
                &entry("敏感样例", sample),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await;
        assert!(result.is_err(), "敏感内容必须被拒绝：{sample}");
    }
}

/// 同标题同值重写：不产生新版本，只刷新元数据。
#[tokio::test]
async fn same_title_same_value_rewrites_in_place() {
    let store = store().await;
    let first = store
        .write(
            MemoryScope::Run,
            "run-2",
            "agent-a",
            &entry("当前目录", "初始在 /home/user"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    let second = store
        .write(
            MemoryScope::Run,
            "run-2",
            "agent-a",
            &entry("当前目录", "初始在 /home/user"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert_eq!(first.id, second.id, "同值重写必须落在同一条记忆上");
    let history = store.history(MemoryScope::Run, "run-2", "当前目录", 10).await.unwrap();
    assert_eq!(history.len(), 1, "同值重写不应制造空版本");
}

/// 同标题新值：旧版本标 `superseded_by`，列表只看到新值，历史链完整。
#[tokio::test]
async fn same_title_new_value_supersedes_old_version() {
    let store = store().await;
    let first = store
        .write(
            MemoryScope::Run,
            "run-2",
            "agent-a",
            &entry("当前目录", "初始在 /home/user"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    let second = store
        .write(
            MemoryScope::Run,
            "run-2",
            "agent-a",
            &entry("当前目录", "切换后位于 /opt/app"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert_ne!(first.id, second.id, "新值必须另起一行，不能覆盖旧版本");
    assert_eq!(second.superseded_by, None, "新版本自己必须是当前有效值");

    let listed = store.list(MemoryScope::Run, "run-2", 10).await.unwrap();
    assert_eq!(listed.len(), 1, "列表默认只返回当前有效版本");
    assert!(listed[0].content.contains("/opt/app"));

    let history = store.history(MemoryScope::Run, "run-2", "当前目录", 10).await.unwrap();
    assert_eq!(history.len(), 2, "历史链应保留旧版本");
    assert_eq!(history[0].id, second.id, "最新版本排在最前");
    assert_eq!(history[1].id, first.id);
    assert_eq!(history[1].superseded_by, Some(second.id), "旧版本必须指向新版本");
    assert!(history[1].content.contains("/home/user"));

    // 被取代的版本不参与后续覆盖判定：再写一次应接在当前有效值后面。
    let third = store
        .write(
            MemoryScope::Run,
            "run-2",
            "agent-a",
            &entry("当前目录", "最终位于 /srv"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    let reloaded = store.list(MemoryScope::Run, "run-2", 10).await.unwrap();
    assert_eq!(reloaded[0].id, third.id);
    let history = store.history(MemoryScope::Run, "run-2", "当前目录", 10).await.unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[1].id, second.id);
    assert_eq!(history[1].superseded_by, Some(third.id));
}

/// 时间衰减：陈旧但标题完全命中的条目，应当排在近期但只命中正文的条目之后。
#[tokio::test]
async fn recency_decay_prefers_recent_entry() {
    let store = store().await;
    let stale = store
        .write(
            MemoryScope::Run,
            "run-decay",
            "agent-a",
            &NewMemory {
                title: "alpha 陈旧结论".to_owned(),
                content: "旧版本".to_owned(),
                confidence: Some(1.0),
                ..Default::default()
            },
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    let fresh = store
        .write(
            MemoryScope::Run,
            "run-decay",
            "agent-a",
            &NewMemory {
                title: "近期观察".to_owned(),
                content: "alpha 新版本".to_owned(),
                confidence: Some(1.0),
                ..Default::default()
            },
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();

    // 把陈旧条目的更新时间推到 4 个半衰期之前：时间权重只剩 1/16。
    let stale_time = now_ms() - RECENCY_HALF_LIFE_MS * 4;
    sqlx::query("UPDATE ts_ai_memory SET updated_at = ? WHERE id = ?")
        .bind(stale_time)
        .bind(stale.id)
        .execute(&store.pool)
        .await
        .unwrap();

    let hits = store.search(MemoryScope::Run, "run-decay", "alpha", 10).await.unwrap();
    assert_eq!(hits.len(), 2, "衰减只改变排序，不能改变返回集合");
    assert_eq!(hits[0].id, fresh.id, "近期低相似条目应超过陈旧高相似条目");
    assert_eq!(hits[1].id, stale.id);
}

/// 置信度：时间与相似度相同时，高置信度条目排在前面。
#[tokio::test]
async fn confidence_breaks_similarity_ties() {
    let store = store().await;
    let low = store
        .write(
            MemoryScope::Run,
            "run-confidence",
            "agent-a",
            &NewMemory {
                title: "端口 低置信".to_owned(),
                content: "待复核".to_owned(),
                confidence: Some(0.2),
                ..Default::default()
            },
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    let high = store
        .write(
            MemoryScope::Run,
            "run-confidence",
            "agent-a",
            &NewMemory {
                title: "端口 高置信".to_owned(),
                content: "已确认".to_owned(),
                confidence: Some(0.9),
                ..Default::default()
            },
            MemorySource::Tool,
            MemoryTrust::Trusted,
        )
        .await
        .unwrap();

    // 两个条目的相似度都是标题全命中 1.0；把更新时间对齐后只比置信度。
    let same_time = now_ms();
    for id in [low.id, high.id] {
        sqlx::query("UPDATE ts_ai_memory SET updated_at = ? WHERE id = ?")
            .bind(same_time)
            .bind(id)
            .execute(&store.pool)
            .await
            .unwrap();
    }

    let hits = store.search(MemoryScope::Run, "run-confidence", "端口", 10).await.unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, high.id, "高置信度条目应排在前");
}

/// 检索命中后刷新 `last_hit_at`，返回值与落库值保持一致。
#[tokio::test]
async fn search_updates_last_hit_at() {
    let store = store().await;
    let written = store
        .write(
            MemoryScope::Run,
            "run-hit",
            "agent-a",
            &entry("命中时间", "记录一次检索命中"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert_eq!(written.last_hit_at, 0, "新写入的条目从未命中");

    let hits = store.search(MemoryScope::Run, "run-hit", "命中时间", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].last_hit_at > 0, "返回条目应带上本次命中时间");

    let reloaded = store.load_by_id(written.id).await.unwrap().unwrap();
    assert_eq!(reloaded.last_hit_at, hits[0].last_hit_at, "落库值应与返回值一致");
}

#[tokio::test]
async fn export_passes_schema_and_rejects_bad_payload() {
    let store = store().await;
    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("范围限制", "禁止测试生产数据库"),
            MemorySource::User,
            MemoryTrust::Trusted,
        )
        .await
        .unwrap();
    let exported = store.export(MemoryScope::Engagement, "default").await.unwrap();
    validate_export(&exported).expect("正常导出应通过 schema 校验");

    let mut broken = exported.clone();
    broken["entries"][0]["scope"] = json!("galaxy");
    assert!(validate_export(&broken).is_err(), "非法 scope 必须被拒绝");
    let mut missing = exported;
    missing["entries"][0].as_object_mut().unwrap().remove("content");
    assert!(validate_export(&missing).is_err(), "缺字段必须被拒绝");
}

/// 软删除只打墓碑：检索与列表都看不到，restore 之后原条目回来。
#[tokio::test]
async fn soft_delete_hides_entry_and_restore_brings_it_back() {
    let store = store().await;
    let written = store
        .write(
            MemoryScope::Agent,
            "agent-c",
            "agent-c",
            &entry("代理配置", "目标走 10.9.0.1:3128 代理"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("写入应成功");

    assert!(store.delete(MemoryScope::Agent, "agent-c", written.id).await.unwrap());
    assert!(
        store.search(MemoryScope::Agent, "agent-c", "代理", 10).await.unwrap().is_empty(),
        "软删除后检索必须为空"
    );
    assert!(
        store.list(MemoryScope::Agent, "agent-c", 10).await.unwrap().is_empty(),
        "软删除后列表也必须为空"
    );

    assert!(
        store.restore(MemoryScope::Agent, "agent-c", written.id).await.unwrap(),
        "30 天保留窗口内应可以恢复"
    );
    let restored = store.search(MemoryScope::Agent, "agent-c", "代理", 10).await.unwrap();
    assert_eq!(restored.len(), 1, "恢复后应重新可检索");
    assert_eq!(restored[0].id, written.id, "恢复的必须是原条目而不是新副本");
}

/// global 作用域独立于交战：同标题在两边各存一份，互不覆盖。
#[tokio::test]
async fn global_scope_is_isolated_from_engagement() {
    let store = store().await;
    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("排查顺序", "先看进程再看网络连接"),
            MemorySource::User,
            MemoryTrust::Trusted,
        )
        .await
        .unwrap();
    store
        .write(
            MemoryScope::Global,
            "default",
            "",
            &entry("排查顺序", "先看登录日志再看进程"),
            MemorySource::User,
            MemoryTrust::Trusted,
        )
        .await
        .unwrap();

    let global = store.list(MemoryScope::Global, "default", 10).await.unwrap();
    let engagement = store.list(MemoryScope::Engagement, "default", 10).await.unwrap();
    assert_eq!(global.len(), 1);
    assert_eq!(engagement.len(), 1);
    assert!(global[0].content.contains("登录日志"), "global 不得被 engagement 覆盖");
    assert!(engagement[0].content.contains("网络连接"));
}

/// 类型、置信度、证据来源写入后按原值回读；越界与未知值按规约归一化。
#[tokio::test]
async fn kind_confidence_and_provenance_round_trip() {
    let store = store().await;
    let written = store
        .write(
            MemoryScope::Run,
            "run-meta",
            "agent-a",
            &NewMemory {
                title: "提权路径".to_owned(),
                content: "目标存在可写服务目录".to_owned(),
                kind: "procedure".to_owned(),
                confidence: Some(0.8),
                provenance: "evidence-42".to_owned(),
                source_run_id: "run-meta".to_owned(),
            },
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert_eq!(written.kind, "procedure");
    assert!((written.confidence - 0.8).abs() < f64::EPSILON);
    assert_eq!(written.provenance, "evidence-42");
    assert_eq!(written.source_run_id, "run-meta");
    assert!(written.superseded_by.is_none(), "新写入的条目不应带取代者");
    assert_eq!(written.deleted_at, 0);

    // 越界置信度夹到上界，而不是把非法数值落库。
    let clamped = store
        .write(
            MemoryScope::Run,
            "run-meta",
            "agent-a",
            &NewMemory {
                title: "越界置信度".to_owned(),
                content: "测试夹紧".to_owned(),
                confidence: Some(7.5),
                ..Default::default()
            },
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert!((clamped.confidence - MAX_MEMORY_CONFIDENCE).abs() < f64::EPSILON);

    // 未知类型落到 fact，空串同样按事实处理。
    let fallback = store
        .write(
            MemoryScope::Run,
            "run-meta",
            "agent-a",
            &NewMemory {
                title: "未知类型".to_owned(),
                content: "测试归一化".to_owned(),
                kind: "rumour".to_owned(),
                ..Default::default()
            },
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .unwrap();
    assert_eq!(fallback.kind, DEFAULT_MEMORY_KIND);
}

/// 导出校验覆盖 global 与 v2 新字段：合法通过，非法 kind / 缺 confidence 拒绝。
#[tokio::test]
async fn export_validation_covers_v2_fields() {
    let store = store().await;
    store
        .write(
            MemoryScope::Global,
            "default",
            "",
            &NewMemory {
                title: "通用流程".to_owned(),
                content: "先收集再验证".to_owned(),
                kind: "preference".to_owned(),
                confidence: Some(0.9),
                ..Default::default()
            },
            MemorySource::User,
            MemoryTrust::Trusted,
        )
        .await
        .unwrap();
    let exported = store.export(MemoryScope::Global, "default").await.unwrap();
    assert_eq!(exported["version"], json!(MEMORY_EXPORT_VERSION));
    validate_export(&exported).expect("global 导出应通过校验");

    let mut bad_kind = exported.clone();
    bad_kind["entries"][0]["kind"] = json!("rumour");
    assert!(validate_export(&bad_kind).is_err(), "非法 kind 必须被拒绝");

    let mut missing_confidence = exported;
    missing_confidence["entries"][0].as_object_mut().unwrap().remove("confidence");
    assert!(validate_export(&missing_confidence).is_err(), "缺 confidence 必须被拒绝");
}

#[test]
fn sensitive_detector_covers_common_shapes() {
    assert!(find_sensitive("password: 123456").is_some());
    assert!(find_sensitive("Bearer token abc").is_some());
    assert!(find_sensitive("-----BEGIN OPENSSH PRIVATE KEY-----").is_some());
    assert!(find_sensitive("ghp_abcdefghijklmnop").is_some());
    assert!(find_sensitive("目标主机开放 8080 端口").is_none());
}
#[tokio::test]
async fn normalized_title_merges_variant_spelling() {
    let store = store().await;
    let first = store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("目标主机端口", "10.0.1.5 开放 445"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("首次写入应成功");
    // 只差内部空格与句尾标点：归一化键相同，必须落到同一行。
    let second = store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry(" 目标 主机端口。", "10.0.1.5 开放 445 与 3389"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("变体写法应合并");
    assert_eq!(second.id, first.id, "归一化标题相同应复用旧行");
    assert_eq!(second.title, "目标 主机端口。", "标题应被新写法覆盖");
    let listed = store.list(MemoryScope::Engagement, "default", 10).await.expect("列表应成功");
    assert_eq!(listed.len(), 1, "合并后库里只应剩一条");
    assert!(listed[0].content.contains("3389"), "正文应更新为新内容");
}

#[tokio::test]
async fn similar_content_returns_hint_without_merging() {
    let store = store().await;
    // 正文刻意写长：相似度按整段文本计算，长正文能让标题差异的影响变小。
    let body = "10.0.1.5 的 445 端口开放，SMB 版本 3.1.1，匿名登录被拒绝，签名要求开启，\
SMB1 已禁用；后续可尝试用已获取的普通域账号做只读枚举，核对共享列表与 ACL 配置，\
并记录每一步的原始回显，便于后续复盘与取证留存；如果只读枚举同样被拒绝，\
改走凭据喷洒之前必须先确认账号锁定策略，避免把账号锁死影响后续行动";
    let first = store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("SMB 探测结论", body),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("首次写入应成功");
    let outcome = store
        .write_with_hint(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("SMB 复测结论", body),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("第二次写入应成功");
    // 标题不同、正文逐字相同：只提示不合并，否则两条不同结论会被静默吞掉。
    let hint = outcome.merge_hint.expect("应该给出疑似重复提示");
    assert_eq!(hint.id, first.id, "提示应指向已有条目");
    assert!(hint.similarity > MERGE_HINT_THRESHOLD, "相似度应超过阈值");
    let listed = store.list(MemoryScope::Engagement, "default", 10).await.expect("列表应成功");
    assert_eq!(listed.len(), 2, "提示不等于合并，两条都应保留");
}

#[tokio::test]
async fn different_kind_never_hints() {
    let store = store().await;
    let body = "10.0.1.5 的 445 端口开放，SMB 版本 3.1.1，匿名登录被拒绝，签名要求开启";
    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("SMB 事实", body),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("事实写入应成功");
    let mut procedure = entry("SMB 流程", body);
    procedure.kind = "procedure".to_owned();
    let outcome = store
        .write_with_hint(
            MemoryScope::Engagement,
            "default",
            "",
            &procedure,
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("流程写入应成功");
    assert!(outcome.merge_hint.is_none(), "类型不同不应提示重复");
}

#[tokio::test]
async fn unchanged_rewrite_has_no_hint() {
    let store = store().await;
    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("重复结论", "同一份正文"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("首次写入应成功");
    let outcome = store
        .write_with_hint(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("重复结论", "同一份正文"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("重写应成功");
    assert!(outcome.merge_hint.is_none(), "同值重写不新建行，不应提示重复");
    let listed = store.list(MemoryScope::Engagement, "default", 10).await.expect("列表应成功");
    assert_eq!(listed.len(), 1, "同值重写不应产生第二条");
}

/// 容量归档：第 5001 条写入后归档「最久未命中」的那条，并从活视图消失。
#[tokio::test]
async fn cap_archives_oldest_unhit_and_hides_from_views() {
    let store = store().await;
    // index 0 命中时间最旧，其余依次更近；置信度一致，排序变量只剩命中时间。
    let rows: Vec<(String, f64, i64)> = (0..5000)
        .map(|index| {
            let title = if index == 0 {
                "唯一归档目标".to_owned()
            } else {
                format!("容量测试条目 {index}")
            };
            (title, 0.9, index as i64 + 1)
        })
        .collect();
    seed_rows(&store, &rows).await;

    let archived_id: i64 =
        sqlx::query_scalar("SELECT id FROM ts_ai_memory WHERE title = ? ORDER BY id ASC LIMIT 1")
            .bind("唯一归档目标")
            .fetch_one(&store.pool)
            .await
            .expect("应能查到目标行");

    // 触发一次真实写入，让容量检查跑起来。
    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("触发归档的新条目", "容量压满后的第 5001 条"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("压满容量后写入仍应成功");

    let archived_at: i64 = sqlx::query_scalar("SELECT archived_at FROM ts_ai_memory WHERE id = ?")
        .bind(archived_id)
        .fetch_one(&store.pool)
        .await
        .expect("应能回查归档时间");
    assert!(archived_at > 0, "最久未命中的条目应被归档");
    let archived_total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ts_ai_memory WHERE archived_at <> 0")
            .fetch_one(&store.pool)
            .await
            .expect("应能统计归档条目");
    assert_eq!(archived_total, 1, "只超出 1 条，应只归档 1 条");

    let listed = store
        .list(MemoryScope::Engagement, "default", MAX_MEMORY_LIST_LIMIT)
        .await
        .expect("列表应成功");
    assert!(listed.iter().all(|item| item.id != archived_id), "列表不应返回已归档条目");

    let hits = store
        .search(MemoryScope::Engagement, "default", "唯一归档目标", 10)
        .await
        .expect("检索应成功");
    // 新写入的条目标题里也带“归档”，检索会命中它；这里只关心被归档的那条。
    assert!(hits.iter().all(|item| item.id != archived_id), "检索不应返回已归档条目");

    let exported = store.export(MemoryScope::Engagement, "default").await.expect("导出应成功");
    let entries = exported["entries"].as_array().expect("导出应含 entries 数组");
    assert_eq!(
        entries.len(),
        MAX_MEMORY_ENTRIES_PER_PROJECT as usize,
        "导出应覆盖整个作用域，不被列表条数上限截断"
    );
    assert!(
        entries.iter().all(|item| item["id"].as_i64() != Some(archived_id)),
        "导出不应包含已归档条目"
    );

    let history = store
        .history(MemoryScope::Engagement, "default", "唯一归档目标", 10)
        .await
        .expect("历史查询应成功");
    assert_eq!(history.len(), 1, "历史链应保留归档条目");
    assert!(history[0].archived_at > 0, "历史链里的归档时间应与落库一致");
}

/// 命中时间相同时，低置信度条目先被归档，而不是按写入顺序淘汰。
#[tokio::test]
async fn cap_archives_low_confidence_before_same_hit_rows() {
    let store = store().await;
    let rows: Vec<(String, f64, i64)> = (0..5000)
        .map(|index| {
            if index == 0 {
                ("低置信度目标".to_owned(), 0.05, 777_i64)
            } else {
                (format!("置信度测试条目 {index}"), 0.95, 777_i64)
            }
        })
        .collect();
    seed_rows(&store, &rows).await;

    store
        .write(
            MemoryScope::Engagement,
            "default",
            "",
            &entry("触发置信度归档", "命中时间全部相同，只比置信度"),
            MemorySource::Tool,
            MemoryTrust::Untrusted,
        )
        .await
        .expect("压满容量后写入仍应成功");

    let archived_at: i64 =
        sqlx::query_scalar("SELECT archived_at FROM ts_ai_memory WHERE title = ?")
            .bind("低置信度目标")
            .fetch_one(&store.pool)
            .await
            .expect("应能回查目标行");
    assert!(archived_at > 0, "低置信度条目应先被归档");
    let archived_total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ts_ai_memory WHERE archived_at <> 0")
            .fetch_one(&store.pool)
            .await
            .expect("应能统计归档条目");
    assert_eq!(archived_total, 1, "其余条目置信度更高，不应被归档");
}
