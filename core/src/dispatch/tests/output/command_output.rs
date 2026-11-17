//! Tests for the command_output callback handler (generic output, exit codes).

use super::*;

/// Build a length-prefixed string payload suitable for `CallbackParser::read_string`.
fn output_payload(text: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u32(&mut buf, text.len() as u32);
    buf.extend_from_slice(text.as_bytes());
    buf
}

/// Build a length-prefixed payload from raw bytes (agent 回传的本地代码页字节)。
fn output_bytes_payload(bytes: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u32(&mut buf, bytes.len() as u32);
    buf.extend_from_slice(bytes);
    buf
}
/// Build a payload with a trailing i32 LE exit code appended after the
/// length-prefixed output string (Specter agent extended format).
fn output_payload_with_exit_code(text: &str, exit_code: i32) -> Vec<u8> {
    let mut buf = output_payload(text);
    buf.extend_from_slice(&exit_code.to_le_bytes());
    buf
}

/// Build registry + database + event bus with a pre-registered sample agent.
async fn setup_with_db() -> (AgentRegistry, Database, EventBus) {
    let db = Database::connect_in_memory().await.expect("in-memory db must succeed");
    let db_clone = db.clone();
    let registry = AgentRegistry::new(db);
    let events = EventBus::new(16);
    registry.insert(sample_agent()).await.expect("insert sample agent");
    (registry, db_clone, events)
}

#[tokio::test]
async fn command_output_happy_path_broadcasts_and_persists() {
    let (registry, database, events) = setup_with_db().await;
    let mut rx = events.subscribe();
    let text = "whoami\nlab\\operator";
    let payload = output_payload(text);

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(result.expect("unwrap"), None);

    // First broadcast: AgentResponse with correct message format.
    let msg = rx.recv().await.expect("should receive agent response");
    let OperatorMessage::AgentResponse(resp) = &msg else {
        panic!("expected AgentResponse, got {msg:?}");
    };
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(
        message.contains(&format!("{} bytes", text.len())),
        "expected message to contain byte count, got {message:?}"
    );
    assert!(
        message.contains("Received Output"),
        "expected 'Received Output' prefix, got {message:?}"
    );
    let kind = resp.info.extra.get("Type").and_then(Value::as_str);
    assert_eq!(kind, Some("Good"));

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].task_id.as_deref(),
        Some("00000063"),
        "synthetic TaskID from request_id when queue context is missing"
    );
}

#[tokio::test]
async fn command_output_empty_output_broadcasts_and_persists_with_synthetic_task_id() {
    let (registry, database, events) = setup_with_db().await;
    let mut rx = events.subscribe();
    // Build a payload whose string content is empty (length-prefix = 0) — e.g. `kill` with no stdout.
    let payload = output_payload("");

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(result.expect("unwrap"), None);

    let msg = rx.recv().await.expect("should receive agent response");
    assert!(
        matches!(msg, OperatorMessage::AgentResponse(_)),
        "expected AgentResponse for empty output so exec_wait can correlate"
    );

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].task_id.as_deref(), Some("00000063"));
    assert!(records[0].output.is_empty());
}

#[tokio::test]
async fn command_output_truncated_payload_returns_error() {
    let (registry, database, events) = setup_with_db().await;
    // Empty payload — cannot even read the length-prefix u32.
    let payload: Vec<u8> = Vec::new();

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    let err = result.expect_err("truncated payload must fail");
    assert!(
        matches!(err, CommandDispatchError::InvalidCallbackPayload { .. }),
        "expected InvalidCallbackPayload, got {err:?}"
    );
}

#[tokio::test]
async fn command_output_stores_exit_code_from_extended_payload() {
    let (registry, database, events) = setup_with_db().await;
    let text = "error output";
    let payload = output_payload_with_exit_code(text, 42);

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records.len(), 1);
    let extra = records[0].extra.as_ref().expect("extra must be present");
    let stored_exit_code =
        extra.get("ExitCode").and_then(Value::as_i64).expect("ExitCode key must exist");
    assert_eq!(stored_exit_code, 42, "exit code must be 42");
}

#[tokio::test]
async fn command_output_without_exit_code_stores_no_exit_code_in_extra() {
    let (registry, database, events) = setup_with_db().await;
    let text = "normal output";
    // Payload without trailing exit code — simulates legacy Havoc demon.
    let payload = output_payload(text);

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records.len(), 1);
    // extra may be present (carries Type/Message/RequestID) but must not have ExitCode.
    if let Some(extra) = &records[0].extra {
        assert!(
            extra.get("ExitCode").is_none(),
            "ExitCode must not be present when payload has no trailing exit code"
        );
    }
}

/// "中文.txt" 的 GBK 字节（中文 Windows 代码页 936）。
const GBK_ZHONGWEN_TXT: &[u8] = &[0xD6, 0xD0, 0xCE, 0xC4, b'.', b't', b'x', b't'];

#[tokio::test]
async fn command_output_decodes_gbk_filename_bytes() {
    let (registry, database, events) = setup_with_db().await;
    // 模拟 `dir C:\` 在中文 Windows 上回传的 GBK 字节，尾部带 NUL 填充。
    let mut raw = GBK_ZHONGWEN_TXT.to_vec();
    raw.push(0);
    let payload = output_bytes_payload(&raw);

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].output, "中文.txt", "GBK 字节必须按 windows-936 解码，且去掉尾部 NUL");
}

#[tokio::test]
async fn command_output_keeps_valid_utf8_untouched() {
    let (registry, database, events) = setup_with_db().await;
    // Phantom 等 Linux agent 回传的就是 UTF-8，解码结果必须逐字一致。
    let text = "目录 /tmp/中文.txt";
    let payload = output_payload(text);

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records[0].output, text);
}

#[tokio::test]
async fn command_output_gbk_with_exit_code_keeps_tail_field() {
    let (registry, database, events) = setup_with_db().await;
    // Specter 在长度前缀正文之后追加 i32 LE 退出码；解码必须只吃正文，尾字段仍要解析。
    let mut payload = output_bytes_payload(GBK_ZHONGWEN_TXT);
    payload.extend_from_slice(&7_i32.to_le_bytes());

    let result = handle_command_output_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(result.is_ok());

    let records = database.agent_responses().list_for_agent(AGENT_ID).await.expect("list records");
    assert_eq!(records[0].output, "中文.txt", "尾部的 i32 不能被当成 GBK 正文");
    let extra = records[0].extra.as_ref().expect("extra must be present");
    assert_eq!(extra.get("ExitCode").and_then(Value::as_i64), Some(7), "ExitCode 尾字段必须保留");
}
