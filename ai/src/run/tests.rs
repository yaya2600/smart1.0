//! AI 运行时、事件回放、取消唤醒与凭证解析单测。

use serde_json::json;

use super::prompt_assembly::{
    build_deregister_plan, force_lesson, trim_session_messages, wants_batch_deregister,
};
use super::*;
use crate::types::{ChatRole, MessageBlock};
use smartlink_database::Database;

/// 运行时释放时，登记在任务追踪器里的后台任务必须被中止，不得继续游离。
#[tokio::test]
async fn background_task_tracker_aborts_pending_tasks_on_shutdown() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct FlagOnDrop(Arc<AtomicBool>);
    impl Drop for FlagOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let tracker = BackgroundTasks::default();
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&dropped);
    // 守卫在构造 future 时即捕获，任务尚未被 poll 就被 abort 时也能观测到释放。
    let guard = FlagOnDrop(flag);
    tracker.spawn(async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    });

    tracker.shutdown();

    tokio::time::timeout(Duration::from_secs(1), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("任务追踪器停机时必须中止已登记的后台任务");
}

/// 取消必须唤醒正在等待的调用方，且「先查标志、再挂起等待」的窗口不能丢通知。
#[tokio::test]
async fn cancel_wakes_waiter_without_losing_notification() {
    let handle = Arc::new(RunHandle::for_test("run-cancel", "alice"));
    let waiter = tokio::spawn({
        let handle = Arc::clone(&handle);
        async move { handle.cancelled().await }
    });
    // 让等待方先跑一步，落在「已建好 notified、还没真正挂起」的位置附近。
    tokio::task::yield_now().await;
    handle.cancel();
    tokio::time::timeout(Duration::from_millis(200), waiter)
        .await
        .expect("取消后等待方应立即返回")
        .expect("等待任务不应 panic");
    assert!(handle.is_cancelled());
}

/// 已经取消之后再调用 cancelled() 也要立刻返回，不能永久挂起。
#[tokio::test]
async fn cancelled_returns_immediately_when_already_cancelled() {
    let handle = RunHandle::for_test("run-cancel-late", "alice");
    handle.cancel();
    tokio::time::timeout(Duration::from_millis(200), handle.cancelled())
        .await
        .expect("已取消时不应等待超时");
}

/// 凭证文件三种写法都要能解析，注释与空行不能当成 key。
#[test]
fn credential_file_accepts_bare_and_key_value_forms() {
    assert_eq!(parse_credential_file("sk-abc\n"), Some("sk-abc".to_owned()));
    assert_eq!(
        parse_credential_file("# 注释\n\nRC_AI_KEY=\"sk-quoted\"\n"),
        Some("sk-quoted".to_owned())
    );
    assert_eq!(
        parse_credential_file("export RC_AI_KEY='sk-exported'\n"),
        Some("sk-exported".to_owned())
    );
    assert_eq!(parse_credential_file("   \n# only comments\n"), None);
}

/// 环境变量为空时回退到凭证文件；环境变量有值时优先用环境变量。
#[test]
fn api_key_resolution_prefers_env_then_file() {
    let path = std::env::temp_dir().join(format!("rc-ai-key-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, "sk-from-file\n").expect("应能写临时凭证文件");
    let path_text = path.to_str().expect("临时路径应为 UTF-8").to_owned();

    temp_env::with_var_unset("RC_AI_TEST_FILE_KEY", || {
        let key = resolve_api_key("RC_AI_TEST_FILE_KEY", None, &path_text, &[])
            .expect("读取凭证文件应成功");
        assert_eq!(key.as_deref(), Some("sk-from-file"));
    });
    temp_env::with_var("RC_AI_TEST_FILE_KEY", Some("sk-from-env"), || {
        let key = resolve_api_key("RC_AI_TEST_FILE_KEY", None, &path_text, &[])
            .expect("环境变量路径应成功");
        assert_eq!(key.as_deref(), Some("sk-from-env"));
    });

    let _ = std::fs::remove_file(&path);
}

/// 设置页保存的明文密钥优先于凭证文件，但仍低于非空环境变量。
#[test]
fn db_secret_overrides_file_but_not_env() {
    let path = std::env::temp_dir().join(format!("rc-ai-key-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, "sk-from-file\n").expect("应能写临时凭证文件");
    let path_text = path.to_str().expect("临时路径应为 UTF-8").to_owned();

    temp_env::with_var_unset("RC_AI_TEST_DB_KEY", || {
        let key = resolve_api_key("RC_AI_TEST_DB_KEY", Some("sk-from-db"), &path_text, &[])
            .expect("设置页密钥应生效");
        assert_eq!(key.as_deref(), Some("sk-from-db"));
    });
    temp_env::with_var("RC_AI_TEST_DB_KEY", Some("sk-from-env"), || {
        let key = resolve_api_key("RC_AI_TEST_DB_KEY", Some("sk-from-db"), &path_text, &[])
            .expect("环境变量应优先");
        assert_eq!(key.as_deref(), Some("sk-from-env"));
    });

    // 空白密钥等同未配置，继续回落到凭证文件。
    temp_env::with_var_unset("RC_AI_TEST_DB_KEY", || {
        let key = resolve_api_key("RC_AI_TEST_DB_KEY", Some("   "), &path_text, &[])
            .expect("空白密钥应回落到文件");
        assert_eq!(key.as_deref(), Some("sk-from-file"));
    });

    let _ = std::fs::remove_file(&path);
}

/// 读取失败只报路径，不得把文件内容或密钥带进错误。
#[test]
fn missing_credential_file_reports_path_only() {
    let path = std::env::temp_dir().join("rc-ai-key-does-not-exist.txt");
    let error = resolve_api_key("RC_AI_TEST_MISSING_KEY", None, path.to_str().unwrap(), &[])
        .expect_err("文件不存在应失败");
    assert!(error.contains("rc-ai-key-does-not-exist.txt"));
    assert!(!error.contains("sk-"));
}

/// 相对凭证路径在 cwd 找不到时，要能落到调用方给的 profile 目录。
///
/// 复现场景：双击 exe 时 cwd 是 exe 目录，profile 在仓库根，
/// `ApiKeyFile = "profiles/rc_ai_key.txt"` 只有从仓库根才能命中。
#[test]
fn relative_credential_file_falls_back_to_profile_base_dir() {
    let root = std::env::temp_dir().join(format!("rc-ai-base-{}", uuid::Uuid::new_v4()));
    let key_dir = root.join("profiles");
    std::fs::create_dir_all(&key_dir).expect("应能创建临时目录");
    let key_path = key_dir.join("rc_ai_key.txt");
    std::fs::write(&key_path, "sk-from-profile-dir\n").expect("应能写临时凭证文件");

    temp_env::with_var_unset("RC_AI_TEST_BASE_KEY", || {
        let key = resolve_api_key(
            "RC_AI_TEST_BASE_KEY",
            None,
            "profiles/rc_ai_key.txt",
            std::slice::from_ref(&root),
        )
        .expect("按基准目录应能读到凭证文件");
        assert_eq!(key.as_deref(), Some("sk-from-profile-dir"));
    });

    let _ = std::fs::remove_dir_all(&root);
}

/// 绝对路径不受基准目录影响，仍然直接读取。
#[test]
fn absolute_credential_file_ignores_base_dirs() {
    let path = std::env::temp_dir().join(format!("rc-ai-abs-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, "sk-absolute\n").expect("应能写临时凭证文件");
    let other = std::env::temp_dir().join("rc-ai-bogus-base");

    temp_env::with_var_unset("RC_AI_TEST_ABS_KEY", || {
        let key = resolve_api_key("RC_AI_TEST_ABS_KEY", None, path.to_str().unwrap(), &[other])
            .expect("绝对路径应直接读取");
        assert_eq!(key.as_deref(), Some("sk-absolute"));
    });

    let _ = std::fs::remove_file(&path);
}

/// 基准目录为空时保持旧行为：相对路径仍按 cwd 解析。
#[test]
fn relative_credential_file_without_base_dir_keeps_cwd_behavior() {
    let candidates = credential_path_candidates("profiles/rc_ai_key.txt", &[]);
    assert_eq!(candidates, vec![std::path::PathBuf::from("profiles/rc_ai_key.txt")]);
}

/// 只有发生过工具调用的回合才值得自动蒸馏；纯聊天必须跳过。
#[test]
fn only_tool_rounds_are_distilled() {
    let plain =
        vec![ChatMessage::user_text("你好"), ChatMessage::assistant_text("你好，有什么可以帮你？")];
    assert!(!has_tool_use(&plain));

    let with_tool = vec![ChatMessage {
        role: ChatRole::Assistant,
        blocks: vec![MessageBlock::ToolUse {
            id: "call-1".to_owned(),
            name: "agent_exec".to_owned(),
            input: json!({ "AgentID": "abc" }),
        }],
    }];
    assert!(has_tool_use(&with_tool));
}

/// 明确的批量清理指令要能被识别，带否定词的不能误触发。
#[test]
fn explicit_batch_deregister_is_detected() {
    assert!(wants_batch_deregister("14 个均为非活跃会话把它去掉"));
    assert!(wants_batch_deregister("清理所有离线 agent"));
    assert!(!wants_batch_deregister("不要删除非活跃会话"));
    assert!(!wants_batch_deregister("列出所有 agent"));
}

/// 强制计划必须覆盖每个离线 agent，并把十进制字符串转成数字。
#[test]
fn plan_targets_every_offline_agent_with_numeric_id() {
    let value = json!([
        {"AgentID": 3381883385_u64, "Active": false},
        {"AgentID": "1234", "Active": true},
        {"AgentID": "4321", "Active": false}
    ]);
    let plan = build_deregister_plan(&value);
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].input["mode"], json!("deregister"));
    assert_eq!(plan[1].input["agent"], json!(4321));
}

/// 动作词决定是否强制模型首轮调用工具；寒暄不强制。
#[test]
fn tool_use_is_forced_only_for_actions() {
    assert!(instruction_requires_tool("把非活跃会话去掉"));
    assert!(instruction_requires_tool("在 agent 上执行 whoami"));
    assert!(!instruction_requires_tool("你好"));
}
/// 只有成功与失败回合进入蒸馏；取消和运行中都不蒸馏。
#[test]
fn auto_distill_covers_done_and_failed_only() {
    assert_eq!(auto_distill_mode(RunStatus::Completed, true), Some(DistillMode::Success));
    assert_eq!(auto_distill_mode(RunStatus::Failed, true), Some(DistillMode::Failure));
    assert_eq!(auto_distill_mode(RunStatus::Cancelled, true), None);
    assert_eq!(auto_distill_mode(RunStatus::Completed, false), None);
}

/// 失败回合即使模型返回 fact，也必须落成 lesson。
#[test]
fn failure_candidates_are_forced_to_lesson() {
    let candidates = vec![DistilledMemory {
        kind: "fact".to_owned(),
        title: "50000 端口被占用导致监听启动失败".to_owned(),
        content: "监听器启动时报端口占用，释放端口后恢复。".to_owned(),
    }];
    let lessons = force_lesson(candidates, DistillMode::Failure);
    assert_eq!(lessons[0].kind, "lesson");
    assert_eq!(lessons[0].title, "50000 端口被占用导致监听启动失败");
}

/// 落盘的历史必须能被运行时读回；这是“重启后模型还记得”的关键路径。
#[tokio::test]
async fn persisted_history_is_loaded_after_restart() {
    let database = Database::connect_in_memory().await.expect("内存数据库应可用");
    let store = ChatSessionStore::new(database.pool().clone());
    let session_id = "session-persist-test";
    let messages =
        vec![ChatMessage::user_text("上一轮的问题"), ChatMessage::assistant_text("上一轮的回答")];
    store.save("alice", session_id, &messages).await.expect("保存应成功");

    // 新运行时模拟进程重启：内存缓存为空，只能从数据库恢复。
    let runtime = AiRuntime::disabled().with_database(&database);
    let loaded = runtime.load_history("alice", session_id).await;

    assert_eq!(loaded.len(), 2);
    assert!(matches!(
        loaded[1].blocks[0],
        crate::types::MessageBlock::Text(ref text) if text == "上一轮的回答"
    ));
}

/// 会话历史按操作员隔离：同一个 ID 对别人等价于不存在（蒸馏走同一路径）。
#[tokio::test]
async fn load_history_is_scoped_by_operator() {
    let database = Database::connect_in_memory().await.expect("内存数据库应可用");
    let store = ChatSessionStore::new(database.pool().clone());
    store
        .save("alice", "session-scope", &[ChatMessage::user_text("机密")])
        .await
        .expect("保存应成功");

    let runtime = AiRuntime::disabled().with_database(&database);
    assert_eq!(runtime.load_history("alice", "session-scope").await.len(), 1);
    assert!(runtime.load_history("bob", "session-scope").await.is_empty());
}

/// 快照与事件流只对发起者开放；其他操作员拿到 Forbidden。
#[tokio::test]
async fn run_snapshot_and_events_are_owner_only() {
    let runtime = AiRuntime::disabled();
    let handle = Arc::new(RunHandle::new(
        RunState {
            run_id: "run-owner".to_owned(),
            operator: "alice".to_owned(),
            session_id: "session-owner".to_owned(),
            instruction: "列出 agent".to_owned(),
            provider: "test".to_owned(),
            model: "test".to_owned(),
            status: RunStatus::Running,
            created_at_ms: 0,
            updated_at_ms: 0,
            output: String::new(),
            error: None,
            stop_reason: None,
            usage: UsageSummary::default(),
            events: Vec::new(),
            events_min_seq: 0,
            next_seq: 0,
        },
        None,
    ));
    runtime.runs.write().await.insert("run-owner".to_owned(), handle);

    assert!(matches!(runtime.snapshot("run-owner", "bob", None).await, Err(AiRunError::Forbidden)));
    assert!(runtime.snapshot("run-owner", "alice", None).await.is_ok());
    assert!(matches!(runtime.subscribe("run-owner", "bob").await, Err(AiRunError::Forbidden)));
    assert!(runtime.subscribe("run-owner", "alice").await.is_ok());
}

/// 事件环超出容量后必须暴露水位；游标落在水位之前时请求 resync。
#[tokio::test]
async fn event_ring_waterline_and_backfill_are_monotonic() {
    let handle = Arc::new(RunHandle::new(
        RunState {
            run_id: "run-waterline".to_owned(),
            operator: "alice".to_owned(),
            session_id: "session-waterline".to_owned(),
            instruction: "压力测试".to_owned(),
            provider: "test".to_owned(),
            model: "test".to_owned(),
            status: RunStatus::Running,
            created_at_ms: 0,
            updated_at_ms: 0,
            output: String::new(),
            error: None,
            stop_reason: None,
            usage: UsageSummary::default(),
            events: Vec::new(),
            events_min_seq: 0,
            next_seq: 0,
        },
        None,
    ));

    for index in 0..(MAX_RUN_EVENTS + 5) {
        handle.emit(RunEventBody::TextDelta { text: index.to_string() }).await;
    }

    let snapshot = handle.snapshot(None).await;
    assert_eq!(snapshot.events.len(), MAX_RUN_EVENTS);
    assert_eq!(snapshot.events_min_seq, 5);
    assert_eq!(snapshot.events.first().map(|event| event.seq), Some(5));
    assert!(
        snapshot.events.windows(2).all(|pair| pair[0].seq < pair[1].seq),
        "事件序号必须严格递增"
    );

    // 没有数据库可补拉：从头回放与旧游标都必须 resync。
    let (_, _, expired) = handle.backfill_after("alice", None).await.expect("归属校验应通过");
    assert!(expired, "内存已淘汰但无数据库，必须 resync");
    let (_, _, expired) = handle.backfill_after("alice", Some(0)).await.expect("归属校验应通过");
    assert!(expired, "游标 0 落在水位之前，必须 resync");

    // 游标仍在水位之内时正常补拉，不触发 resync。
    let (_, events, expired) =
        handle.backfill_after("alice", Some(10)).await.expect("归属校验应通过");
    assert!(!expired);
    assert_eq!(events.first().map(|event| event.seq), Some(11));
    assert_eq!(events.last().map(|event| event.seq), Some(504));
}

/// 预算摘要默认值必须是全 0，供历史 run 从数据库重建时回落。
#[test]
fn usage_summary_default_is_all_zero() {
    let usage = UsageSummary::default();
    assert_eq!(usage.tier, "");
    assert_eq!(usage.effective_input_tokens, 0);
    assert_eq!(usage.input_tokens, 0);
    assert_eq!(usage.output_tokens, 0);
    assert_eq!(usage.cached_input_tokens, 0);
    assert!(usage.estimated_cost_usd.abs() < f64::EPSILON);
}

/// 新增的预算错误必须带可读中文，且把关键字段带进消息里。
#[test]
fn new_budget_errors_have_readable_messages() {
    assert!(AiRunError::InvalidTier("huge".to_owned()).to_string().contains("huge"));
    assert!(AiRunError::BudgetPreExceeded { estimated: 10, budget: 8 }.to_string().contains("10"));
    assert!(AiRunError::BudgetPreExceeded { estimated: 10, budget: 8 }.to_string().contains("8"));
}

/// 事件合批落库后序号与内存一致；收尾冲刷能立刻从数据库读回终态事件。
#[tokio::test]
async fn event_persister_batches_in_order_and_flushes_before_return() {
    let database = Database::connect_in_memory().await.expect("内存库应可初始化");
    let store = RunStore::new(database.pool().clone());
    let handle = Arc::new(RunHandle::new(
        RunState {
            run_id: "run-persist".to_owned(),
            operator: "alice".to_owned(),
            session_id: "session-persist".to_owned(),
            instruction: "落库测试".to_owned(),
            provider: "test".to_owned(),
            model: "test".to_owned(),
            status: RunStatus::Running,
            created_at_ms: 0,
            updated_at_ms: 0,
            output: String::new(),
            error: None,
            stop_reason: None,
            usage: UsageSummary::default(),
            events: Vec::new(),
            events_min_seq: 0,
            next_seq: 0,
        },
        Some(store.clone()),
    ));

    for index in 0..10_u64 {
        handle.emit(RunEventBody::TextDelta { text: index.to_string() }).await;
    }
    handle.flush_events().await;

    let rows = store.load_events("run-persist", None).await.expect("读取应成功");
    let seqs: Vec<u64> = rows.iter().map(|row| row.seq).collect();
    assert_eq!(seqs, (0..10_u64).collect::<Vec<_>>(), "合批落库不得丢事件或乱序");

    // 收尾：先落状态行再冲刷，读库时应包含最后一条 status 事件。
    handle.finish_without_loop(RunStatus::Cancelled, StopReason::Cancelled).await;
    let rows = store.load_events("run-persist", None).await.expect("读取应成功");
    assert_eq!(rows.len(), 11, "终态事件必须在返回前落库");
    let last: RunEventBody = serde_json::from_str(&rows.last().expect("至少一条事件").body_json)
        .expect("事件正文应为合法 JSON");
    assert!(matches!(last, RunEventBody::Status { .. }), "最后一条应为状态事件");
}

/// 内存环淘汰后立刻补拉：`backfill_after` 读库前先冲刷在途批次，补出完整无空洞序列。
#[tokio::test]
async fn backfill_after_flushes_pending_events_before_db_read() {
    let database = Database::connect_in_memory().await.expect("内存库应可初始化");
    let store = RunStore::new(database.pool().clone());
    let handle = Arc::new(RunHandle::new(
        RunState {
            run_id: "run-backfill-flush".to_owned(),
            operator: "alice".to_owned(),
            session_id: "session-bf".to_owned(),
            instruction: "补拉冲刷".to_owned(),
            provider: "test".to_owned(),
            model: "test".to_owned(),
            status: RunStatus::Running,
            created_at_ms: 0,
            updated_at_ms: 0,
            output: String::new(),
            error: None,
            stop_reason: None,
            usage: UsageSummary::default(),
            events: Vec::new(),
            events_min_seq: 0,
            next_seq: 0,
        },
        Some(store),
    ));

    let total = MAX_RUN_EVENTS + 10;
    for index in 0..total {
        handle.emit(RunEventBody::TextDelta { text: index.to_string() }).await;
    }
    // 不手工调用 flush_events，直接补拉：应自动先 flush 再从 SQLite 补齐全部序号。
    let (_, events, expired) = handle.backfill_after("alice", None).await.expect("补拉应成功");
    assert!(!expired, "读库前已先冲刷在途批次，不应出现虚假空洞");
    assert_eq!(events.len(), total);
    assert_eq!(events.first().map(|e| e.seq), Some(0));
    assert_eq!(events.last().map(|e| e.seq), Some((total - 1) as u64));
}

/// 裁剪上限落在 ToolResult 或 Assistant 上时，必须回退到该轮的 User 起点，
/// 既不切出孤儿 ToolResult，也不让 Anthropic 收到 Assistant 开头的历史。
#[test]
fn trim_session_messages_backs_off_to_user_boundary() {
    let messages = vec![
        ChatMessage::user_text("检查主机"),
        ChatMessage {
            role: ChatRole::Assistant,
            blocks: vec![MessageBlock::ToolUse {
                id: "call-1".to_owned(),
                name: "remote_list".to_owned(),
                input: json!({}),
            }],
        },
        ChatMessage::tool_result("call-1", "ok", false),
        ChatMessage::assistant_text("已完成"),
    ];
    // max_messages=2 会让裸切点落到索引 2（ToolResult），必须回退到索引 0（User）。
    let trimmed = trim_session_messages(messages, 2);
    assert_eq!(trimmed.len(), 4);
    assert!(context_bridge::is_valid_history_start(&trimmed[0]), "裁剪后首条必须是普通 User 起点");
}

/// 取消或超时导致末尾留下未应答或只应答一半的 ToolUse 批次时，必须整批剥离，避免后续会话永久 400。
#[test]
fn strip_trailing_unpaired_tools_removes_incomplete_batches_and_keeps_complete_ones() {
    let two_calls = ChatMessage {
        role: ChatRole::Assistant,
        blocks: vec![
            MessageBlock::ToolUse {
                id: "c1".to_owned(),
                name: "agent_exec".to_owned(),
                input: json!({}),
            },
            MessageBlock::ToolUse {
                id: "c2".to_owned(),
                name: "agent_exec".to_owned(),
                input: json!({}),
            },
        ],
    };

    // 情况 1：一个结果都没回来就取消。
    let no_results =
        trim_session_messages(vec![ChatMessage::user_text("q"), two_calls.clone()], 10);
    assert_eq!(no_results.len(), 1);
    assert_eq!(no_results[0].role, ChatRole::User);

    // 情况 2：只回填了 c1、c2 未完成就中断。
    let partial_results = trim_session_messages(
        vec![
            ChatMessage::user_text("q"),
            two_calls.clone(),
            ChatMessage::tool_result("c1", "r1", false),
        ],
        10,
    );
    assert_eq!(partial_results.len(), 1);

    // 情况 3：c1 与 c2 均已回填，完整配对必须保留。
    let complete = trim_session_messages(
        vec![
            ChatMessage::user_text("q"),
            two_calls,
            ChatMessage::tool_result("c1", "r1", false),
            ChatMessage::tool_result("c2", "r2", false),
        ],
        10,
    );
    assert_eq!(complete.len(), 4);
}

/// 仅保存预算而无供应商时，即使环境变量存在 RC_AI_API_KEY 也不得合成空 base_url 供应商导致启动崩溃。
#[test]
fn empty_providers_with_api_key_env_starts_in_disabled_state() {
    let profile = Profile {
        ai: Some(AiConfig::from_providers(Vec::new(), String::new())),
        ..Profile::default()
    };

    temp_env::with_var("RC_AI_API_KEY", Some("sk-dummy-key-for-test"), || {
        let runtime = AiRuntime::from_profile(&profile)
            .expect("空供应商配置不应因 RC_AI_API_KEY 触发空 base_url 启动失败");
        let status = runtime.status_view();
        assert!(!status.available, "无供应商时 AI 应处于未启用态");
        assert!(status.providers.is_empty(), "不应合成幽灵 default 供应商");
        let disabled_reason =
            runtime.runtime.read().unwrap_or_else(|p| p.into_inner()).disabled_reason.clone();
        assert!(disabled_reason.is_some(), "未启用态应给出可读提示");
    });
}

/// 运行期热重载成功时立即生效，配置非法时保留旧状态不变。
#[test]
fn reload_switches_providers_and_preserves_old_state_on_error() {
    let runtime = AiRuntime::disabled();
    assert!(!runtime.available());

    let valid_spec = AiProviderConfig {
        id: "p1".to_owned(),
        label: "主服务".to_owned(),
        kind: "openai".to_owned(),
        base_url: "https://api.example.com/v1".to_owned(),
        api_key_env: "NON_EXISTENT_TEST_ENV_KEY_XYZ".to_owned(),
        api_key_file: String::new(),
        models: vec!["m1".to_owned()],
        default_model: "m1".to_owned(),
        max_tokens: 4096,
        context_window_tokens: None,
        output_reserve_tokens: None,
        input_price_per_million: None,
        output_price_per_million: None,
        cached_input_price_per_million: None,
        vision: Some(true),
    };
    let mut secrets = HashMap::new();
    secrets.insert("p1".to_owned(), "sk-hot-reload-1234".to_owned());
    runtime
        .reload(AiConfig::from_providers(vec![valid_spec.clone()], "p1".to_owned()), Some(&secrets))
        .expect("合法配置热重载应成功");
    assert!(runtime.available());
    let view = runtime.status_view();
    assert_eq!(view.default_provider.as_deref(), Some("p1"));
    assert!(view.providers[0].capabilities.vision, "OpenAI 兼容供应商配置 vision=true 时必须生效");

    // 非法协议类型应被拒绝且不破坏当前可用状态。
    let mut broken = valid_spec;
    broken.kind = "unknown_proto".to_owned();
    assert!(
        runtime
            .reload(AiConfig::from_providers(vec![broken], "p1".to_owned()), Some(&secrets))
            .is_err()
    );
    assert!(runtime.available(), "非法重载失败后必须保留旧配置");
}
