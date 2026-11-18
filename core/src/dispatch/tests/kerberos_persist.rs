//! P27 回归测试：Kerberos 回执必须同时落库（`ts_agent_responses`）与广播。
//!
//! 背景：修 P27 之前，六个 Kerberos 回执分支只调 `broadcast` 不写数据库，
//! 前端刷新或 `agent_output` 游标轮询后这些行就永久丢失。本文件直接查
//! `agent_responses().list_for_agent(...)`，钉死「落库」这一条不变量。

use super::super::kerberos::handle_kerberos_callback;
use super::kerberos::{build_kerberos_payload, push_session_header, push_ticket, push_u32};
use crate::EventBus;
use red_cell_common::demon::{DemonCommand, DemonKerberosCommand};

/// 测试用 agent 标识，与 `tests/kerberos.rs` 保持同值便于对照。
const AGENT_ID: u32 = 0xCAFE_BABE;

/// 测试用请求标识，落库后应原样保存。
const REQUEST_ID: u32 = 42;

/// Ptt 成功：应写入一条 `Good` 记录，命令号必须是 CommandKerberos。
#[tokio::test]
async fn kerberos_ptt_success_persists_good_response() {
    let events = EventBus::new(8);
    let (database, registry) = super::common::test_db_registry().await;
    super::common::seed_agent(&registry, AGENT_ID).await;

    let mut body = Vec::new();
    push_u32(&mut body, 1); // success = 1
    let payload = build_kerberos_payload(DemonKerberosCommand::Ptt, &body);

    let result =
        handle_kerberos_callback(&registry, &database, &events, AGENT_ID, REQUEST_ID, &payload)
            .await;
    assert!(result.is_ok(), "Ptt 回执处理不应报错: {result:?}");

    let rows = database.agent_responses().list_for_agent(AGENT_ID).await.expect("读取落库回执");
    assert_eq!(rows.len(), 1, "Ptt 成功应落库一条记录");

    let row = &rows[0];
    assert_eq!(row.agent_id, AGENT_ID);
    assert_eq!(row.command_id, u32::from(DemonCommand::CommandKerberos));
    assert_eq!(row.request_id, REQUEST_ID);
    assert_eq!(row.response_type, "Good");
    assert_eq!(row.message, "Successfully imported the Kerberos ticket");
    assert!(row.output.is_empty(), "Ptt 没有附加输出");
}

/// Klist 成功：应写入一条 `Info` 记录，output 里带票据服务器名。
#[tokio::test]
async fn kerberos_klist_success_persists_info_output() {
    let events = EventBus::new(8);
    let (database, registry) = super::common::test_db_registry().await;
    super::common::seed_agent(&registry, AGENT_ID).await;

    let mut body = Vec::new();
    push_u32(&mut body, 1); // success = 1
    push_u32(&mut body, 1); // session_count = 1
    push_session_header(
        &mut body,
        "alice",
        "EXAMPLE.LOCAL",
        0x1111_2222,
        0,
        1,
        "S-1-5-21-1",
        0,
        0,
        2,
        "Kerberos",
        "DC01",
        "example.local",
        "alice@example.local",
        1, // ticket_count = 1
    );
    push_ticket(
        &mut body,
        "alice",
        "EXAMPLE.LOCAL",
        "krbtgt/EXAMPLE.LOCAL",
        "EXAMPLE.LOCAL",
        0,
        0,
        0,
        0,
        0,
        0,
        18,
        0x40E1_0000,
        &[0xAA, 0xBB], // 票据字节，非空会多打一行 Ticket
    );
    let payload = build_kerberos_payload(DemonKerberosCommand::Klist, &body);

    let result =
        handle_kerberos_callback(&registry, &database, &events, AGENT_ID, REQUEST_ID, &payload)
            .await;
    assert!(result.is_ok(), "Klist 回执处理不应报错: {result:?}");

    let rows = database.agent_responses().list_for_agent(AGENT_ID).await.expect("读取落库回执");
    assert_eq!(rows.len(), 1, "Klist 成功应落库一条记录");

    let row = &rows[0];
    assert_eq!(row.response_type, "Info");
    assert_eq!(row.message, "Kerberos tickets:");
    assert!(
        row.output.contains("krbtgt/EXAMPLE.LOCAL"),
        "output 应包含票据服务器名，实际: {}",
        row.output
    );
}

/// Luid 失败：应写入一条 `Error` 记录，且消息保持原样。
#[tokio::test]
async fn kerberos_luid_failure_persists_error_response() {
    let events = EventBus::new(8);
    let (database, registry) = super::common::test_db_registry().await;
    super::common::seed_agent(&registry, AGENT_ID).await;

    let mut body = Vec::new();
    push_u32(&mut body, 0); // success = 0
    let payload = build_kerberos_payload(DemonKerberosCommand::Luid, &body);

    let result =
        handle_kerberos_callback(&registry, &database, &events, AGENT_ID, REQUEST_ID, &payload)
            .await;
    assert!(matches!(result, Ok(None)), "Luid 失败应返回 Ok(None)");

    let rows = database.agent_responses().list_for_agent(AGENT_ID).await.expect("读取落库回执");
    assert_eq!(rows.len(), 1, "Luid 失败也应落库一条记录");

    let row = &rows[0];
    assert_eq!(row.response_type, "Error");
    assert_eq!(row.message, "Failed to obtain the current logon ID");
    assert!(row.output.is_empty());
}
