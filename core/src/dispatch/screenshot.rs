use std::collections::BTreeMap;

use base64::Engine as _;
use red_cell_common::demon::DemonCommand;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;

use crate::image_encode::{DEFAULT_JPEG_QUALITY, DEFAULT_SCALE, EncodeOptions, prepare};
use crate::image_format::ImageFormat;
use crate::{AgentRegistry, Database, EventBus, LootRecord};

use super::{
    AgentResponseEntry, CallbackParser, CommandDispatchError, agent_response_event_with_extra,
    broadcast_and_persist_agent_response, enrich_loot_context_with_request_id, insert_loot_record,
    loot_context, loot_new_event, metadata_with_context, persist_agent_response_record,
    win32_error_code_name,
};

/// 卡片视图自动抓图使用的内部命令行标记：服务端识别后只覆写轻量缩略图，不污染 `ts_loot`。
pub const CARD_THUMBNAIL_COMMAND_LINE: &str = "__card_thumbnail__";

/// Agent 缩略图在 `ts_settings` 里的键名前缀，与前端 `remote_thumb_get("agent://<id>")` 对齐。
const AGENT_THUMB_KEY_PREFIX: &str = "remote.thumb.agent://";

/// 卡片缩略图编码缩放比例：将 1080p 原图压缩为 ~40 KiB JPEG，避免撑爆 SQLite。
const THUMB_SCALE: f64 = DEFAULT_SCALE;

/// 把截图字节压缩成轻量 JPEG data URL 覆写到 `ts_settings`；失败仅告警不阻断主流程。
///
/// 图片解码/缩放/JPEG 编码是 CPU 密集同步操作，放进 blocking 线程池，
/// 避免多台 Agent 并发回传截图时阻塞 Tokio 异步工作线程。
async fn save_agent_thumbnail(database: &Database, agent_id: u32, bytes: &[u8]) {
    let owned = bytes.to_vec();
    let encoded = tokio::task::spawn_blocking(move || {
        let format = ImageFormat::sniff(&owned);
        let frame = prepare(
            &owned,
            format,
            EncodeOptions { scale: THUMB_SCALE, quality: DEFAULT_JPEG_QUALITY, region: None },
        )
        .ok()?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&frame.bytes);
        Some(format!("data:image/jpeg;base64,{b64}"))
    })
    .await;
    let data_url = match encoded {
        Ok(Some(data_url)) => data_url,
        Ok(None) => {
            warn!(agent_id = format_args!("0x{agent_id:08X}"), "Agent 缩略图压缩失败，跳过写入");
            return;
        }
        Err(error) => {
            warn!(agent_id = format_args!("0x{agent_id:08X}"), %error, "Agent 缩略图压缩任务异常中止");
            return;
        }
    };
    let key = format!("{AGENT_THUMB_KEY_PREFIX}{agent_id:08x}");
    if let Err(error) = database.settings().set(&key, &data_url).await {
        warn!(agent_id = format_args!("0x{agent_id:08X}"), %error, "Agent 缩略图写入设置表失败");
    }
}

pub(super) async fn handle_screenshot_callback(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut parser = CallbackParser::new(payload, u32::from(DemonCommand::CommandScreenshot));
    let success = parser.read_u32("screenshot success")?;
    let context = loot_context(registry, agent_id, request_id).await;

    if success == 0 {
        // Legacy Demon builds send only the 4-byte success=0 field with no
        // error_reason/error_code.  Fall back to a generic message rather than
        // returning an error that drops the failure event entirely.
        let message = if parser.is_empty() {
            "Failed to take a screenshot".to_string()
        } else {
            let error_reason = parser.read_string("error reason")?;
            let error_code = parser.read_u32("error code")?;
            if error_reason.is_empty() {
                format!("Failed to take a screenshot [0x{error_code:08X}]")
            } else {
                match win32_error_code_name(error_code) {
                    Some(name) => {
                        format!(
                            "Failed to take a screenshot: {error_reason} [{name} 0x{error_code:08X}]"
                        )
                    }
                    None => {
                        format!("Failed to take a screenshot: {error_reason} [0x{error_code:08X}]")
                    }
                }
            }
        };
        // 失败也必须落一条终态行：`/agents/{id}/output` 只读 agent_responses 表，
        // 只广播不落库会让 `agent exec --wait` 永远等不到结果（表现为 exit 5 超时）。
        broadcast_and_persist_agent_response(
            database,
            events,
            AgentResponseEntry {
                agent_id,
                command_id: u32::from(DemonCommand::CommandScreenshot),
                request_id,
                kind: "Error".to_owned(),
                message,
                extra: BTreeMap::new(),
                output: String::new(),
            },
            &context,
        )
        .await?;
        return Ok(None);
    }

    let bytes = parser.read_bytes("screenshot bytes")?;
    if bytes.is_empty() {
        // 空图同样按失败终态落库，保证 CLI 轮询能拿到明确的失败行。
        broadcast_and_persist_agent_response(
            database,
            events,
            AgentResponseEntry {
                agent_id,
                command_id: u32::from(DemonCommand::CommandScreenshot),
                request_id,
                kind: "Error".to_owned(),
                message: "Failed to take a screenshot".to_owned(),
                extra: BTreeMap::new(),
                output: String::new(),
            },
            &context,
        )
        .await?;
        return Ok(None);
    }

    // 无论是卡片自动抓图还是手动截图，都顺手刷新单机覆盖式缩略图缓存。
    save_agent_thumbnail(database, agent_id, &bytes).await;

    // 卡片视图自动抓图：不入 `ts_loot`、不落大 BMP 文件，避免刷屏污染「抓取结果」。
    if context.command_line.trim() == CARD_THUMBNAIL_COMMAND_LINE {
        events.broadcast(agent_response_event_with_extra(
            agent_id,
            u32::from(DemonCommand::CommandScreenshot),
            request_id,
            "Good",
            "Thumbnail updated",
            BTreeMap::from([("MiscType".to_owned(), Value::String("thumbnail".to_owned()))]),
            String::new(),
        )?);
        return Ok(None);
    }

    let timestamp = OffsetDateTime::now_utc();
    let captured_at = timestamp.format(&Rfc3339)?;
    // 容器格式按字节判定：Archon / Specter 返回 BMP，Phantom 返回 PNG。
    // 只改扩展名不够，HTTP Content-Type 也要按同一结果返回（见 api/loot.rs）。
    let extension = ImageFormat::sniff(&bytes).extension();
    let stem = timestamp
        .format(
            &time::format_description::parse(
                "Desktop_[day].[month].[year]-[hour].[minute].[second]",
            )
            .map_err(|error| CommandDispatchError::InvalidCallbackPayload {
                command_id: u32::from(DemonCommand::CommandScreenshot),
                message: error.to_string(),
            })?,
        )
        .map_err(CommandDispatchError::Timestamp)?;
    let name = format!("{stem}.{extension}");

    let record = insert_loot_record(
        database,
        LootRecord {
            id: None,
            agent_id,
            kind: "screenshot".to_owned(),
            name: name.clone(),
            file_path: None,
            size_bytes: Some(i64::try_from(bytes.len()).unwrap_or(i64::MAX)),
            captured_at: captured_at.clone(),
            data: Some(bytes.clone()),
            metadata: Some(metadata_with_context(
                [
                    ("request_id".to_owned(), Value::String(format!("{request_id:X}"))),
                    ("captured_at".to_owned(), Value::String(captured_at.clone())),
                ],
                &context,
                request_id,
            )),
            storage_path: None,
        },
    )
    .await?;

    events.broadcast(loot_new_event(
        &record,
        u32::from(DemonCommand::CommandScreenshot),
        request_id,
        &context,
    )?);

    // 终态行单独落库：下面那条广播带整张图（Base64 约 20 MB），既不该进数据库，
    // 也不该被 CLI 的 `agent output` 轮询拉到；这里补一条紧凑终态（仅文件名 + LootID），
    // 让 `agent exec --wait` 能在 `/output` 里按 task_id 对上并收口。
    // 与 `broadcast_and_persist_agent_response` 保持同一套 task_id 合成规则，
    // 确保 `/output` 里的行能按 `{:08X}` 与提交时分配的 job_id 对上。
    let terminal_context = enrich_loot_context_with_request_id(&context, request_id);
    persist_agent_response_record(
        database,
        &AgentResponseEntry {
            agent_id,
            command_id: u32::from(DemonCommand::CommandScreenshot),
            request_id,
            kind: "Good".to_owned(),
            message: format!("Screenshot saved: {name}"),
            extra: BTreeMap::from([
                ("MiscType".to_owned(), Value::String("screenshot".to_owned())),
                ("LootID".to_owned(), Value::String(record.id.unwrap_or_default().to_string())),
                ("MiscData2".to_owned(), Value::String(name.clone())),
            ]),
            output: String::new(),
        },
        &terminal_context,
    )
    .await?;

    // 截图已落盘成 loot，广播只带 LootID / 字节数 / 文件名，不再把几十 MB PNG 编成 Base64 塞进事件总线；
    // 前端通过 `loot_get_bytes` 零 Base64 直读原始字节。
    events.broadcast(agent_response_event_with_extra(
        agent_id,
        u32::from(DemonCommand::CommandScreenshot),
        request_id,
        "Good",
        "Successful took screenshot",
        BTreeMap::from([
            ("MiscType".to_owned(), Value::String("screenshot".to_owned())),
            ("LootID".to_owned(), Value::String(record.id.unwrap_or_default().to_string())),
            ("SizeBytes".to_owned(), Value::Number((bytes.len() as u64).into())),
            ("MiscData2".to_owned(), Value::String(name)),
        ]),
        String::new(),
    )?);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use red_cell_common::app_event::AppEvent;
    use serde_json::Value;

    use super::*;
    use crate::{AgentRegistry, Database, EventBus};

    const AGENT_ID: u32 = 0xABCD_0001;
    const REQUEST_ID: u32 = 0x42;

    fn push_u32(buf: &mut Vec<u8>, value: u32) {
        buf.extend_from_slice(&value.to_le_bytes());
    }

    fn sample_agent() -> red_cell_common::AgentRecord {
        red_cell_common::AgentRecord {
            agent_id: AGENT_ID,
            active: true,
            reason: String::new(),
            note: String::new(),
            hostname: "wkstn-01".to_owned(),
            username: "operator".to_owned(),
            domain_name: "lab".to_owned(),
            external_ip: "127.0.0.1".to_owned(),
            internal_ip: "10.0.0.25".to_owned(),
            process_name: "explorer.exe".to_owned(),
            process_path: "C:\\Windows\\explorer.exe".to_owned(),
            base_address: 0x1000,
            process_pid: 1337,
            process_tid: 7331,
            process_ppid: 512,
            process_arch: "x64".to_owned(),
            elevated: true,
            os_version: "Windows 11".to_owned(),
            os_build: 0,
            os_arch: "x64".to_owned(),
            sleep_delay: 10,
            sleep_jitter: 25,
            kill_date: None,
            working_hours: None,
            first_call_in: "2026-03-09T20:00:00Z".to_owned(),
            last_call_in: "2026-03-09T20:00:00Z".to_owned(),
            archon_magic: None,
        }
    }

    /// Build registry, database, and event bus with a pre-registered sample agent.
    async fn setup() -> (AgentRegistry, Database, EventBus) {
        let db = Database::connect_in_memory().await.expect("in-memory db must succeed");
        let registry = AgentRegistry::new(db.clone());
        let events = EventBus::new(16);
        registry.insert(sample_agent()).await.expect("insert sample agent");
        (registry, db, events)
    }

    /// Build a payload with `success=1` and the given image bytes.
    fn success_payload(image_bytes: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        push_u32(&mut buf, 1); // success = 1
        push_u32(&mut buf, image_bytes.len() as u32);
        buf.extend_from_slice(image_bytes);
        buf
    }

    /// Build a failure payload with the given error reason and Win32 error code.
    fn failure_payload_with(reason: &str, code: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        push_u32(&mut buf, 0); // success = 0
        push_u32(&mut buf, reason.len() as u32);
        buf.extend_from_slice(reason.as_bytes());
        push_u32(&mut buf, code);
        buf
    }

    /// Build a payload with `success=0` and a representative error reason/code.
    fn failure_payload() -> Vec<u8> {
        failure_payload_with("GetDC(NULL) failed -- NULL display DC", 0x0000_0578)
    }

    /// Build a payload with `success=1` but zero-length bytes.
    fn empty_bytes_payload() -> Vec<u8> {
        let mut buf = Vec::new();
        push_u32(&mut buf, 1); // success = 1
        push_u32(&mut buf, 0); // length = 0
        buf
    }

    /// Success path: stores loot and broadcasts loot-new + screenshot events.
    #[tokio::test]
    async fn success_stores_loot_and_broadcasts_two_events() {
        let (registry, db, events) = setup().await;
        let mut rx = events.subscribe();

        let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let payload = success_payload(&png);

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_ok());
        assert_eq!(result.expect("unwrap"), None);

        // First broadcast: loot-new event.
        let msg1 = rx.recv().await.expect("should receive loot-new event");
        let AppEvent::AgentResponse(loot_resp) = &msg1 else {
            panic!("expected AgentResponse (loot-new), got {msg1:?}");
        };
        assert_eq!(loot_resp.info.extra.get("MiscType").and_then(Value::as_str), Some("loot-new"),);
        assert_eq!(loot_resp.info.demon_id, format!("{AGENT_ID:08X}"));

        // Second broadcast: screenshot download-complete response.
        let msg2 = rx.recv().await.expect("should receive screenshot response");
        let AppEvent::AgentResponse(resp) = &msg2 else {
            panic!("expected AgentResponse (screenshot), got {msg2:?}");
        };
        assert_eq!(resp.info.extra.get("Type").and_then(Value::as_str), Some("Good"),);
        assert_eq!(resp.info.extra.get("MiscType").and_then(Value::as_str), Some("screenshot"),);

        // 截图事件不再携带整张图 Base64，只携带 LootID / SizeBytes / 文件名。
        assert!(
            !resp.info.extra.contains_key("MiscData"),
            "screenshot event must not embed base64"
        );
        assert!(
            resp.info.extra.get("LootID").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
            "screenshot event must carry LootID"
        );
        assert_eq!(
            resp.info.extra.get("SizeBytes").and_then(Value::as_u64),
            Some(png.len() as u64)
        );

        // Verify MiscData2 is a Desktop_*.png filename.
        let misc_data2 = resp.info.extra.get("MiscData2").and_then(Value::as_str).expect("unwrap");
        assert!(
            misc_data2.starts_with("Desktop_") && misc_data2.ends_with(".png"),
            "expected Desktop_*.png filename, got {misc_data2}"
        );

        // Verify loot record persisted in the database.
        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert_eq!(loot_records.len(), 1);
        assert_eq!(loot_records[0].kind, "screenshot");
        assert_eq!(loot_records[0].agent_id, AGENT_ID);
        // 截图同样落盘：库里只留路径，内容要能从磁盘读回来。
        assert!(loot_records[0].data.is_none(), "截图不应再内联进库");
        let storage_path = loot_records[0].storage_path.clone().expect("截图应落盘并记录路径");
        assert_eq!(tokio::fs::read(&storage_path).await.expect("读回截图"), png);
        tokio::fs::remove_file(&storage_path).await.expect("清理截图文件");
        assert_eq!(loot_records[0].name, misc_data2);
    }

    /// Archon / Specter 返回 24 位 BMP：落盘名必须保留 .bmp，
    /// 不能沿用历史硬编码的 .png。
    #[tokio::test]
    async fn bmp_screenshot_uses_bmp_extension() {
        let (registry, db, events) = setup().await;
        // 最小 BMP 头：文件类型 "BM" + 文件长度字段，足够触发魔数判定。
        let bmp = vec![b'B', b'M', 0x36, 0x00, 0x0C, 0x00, 0x00, 0x00];
        let payload = success_payload(&bmp);

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_ok());

        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert_eq!(loot_records.len(), 1);
        assert!(
            loot_records[0].name.starts_with("Desktop_") && loot_records[0].name.ends_with(".bmp"),
            "expected Desktop_*.bmp filename, got {}",
            loot_records[0].name
        );
        // 截图落盘后要顺手清掉临时文件，避免反复跑测试堆积垃圾。
        if let Some(path) = loot_records[0].storage_path.clone() {
            tokio::fs::remove_file(path).await.expect("清理截图文件");
        }
    }

    /// Failure path (success=0): broadcasts error with reason and code, stores no loot.
    #[tokio::test]
    async fn failure_broadcasts_error_and_stores_no_loot() {
        let (registry, db, events) = setup().await;
        let mut rx = events.subscribe();

        let payload = failure_payload();

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_ok());
        assert_eq!(result.expect("unwrap"), None);

        // Should receive exactly one error broadcast.
        let msg = rx.recv().await.expect("should receive error event");
        let AppEvent::AgentResponse(resp) = &msg else {
            panic!("expected AgentResponse, got {msg:?}");
        };
        assert_eq!(resp.info.extra.get("Type").and_then(Value::as_str), Some("Error"));

        // The message body must include the error reason and the hex error code.
        let msg_body = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
        assert!(
            msg_body.contains("GetDC(NULL) failed -- NULL display DC"),
            "expected reason in message, got: {msg_body}"
        );
        assert!(
            msg_body.contains("0x00000578"),
            "expected hex error code in message, got: {msg_body}"
        );

        // No loot record should be stored.
        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert!(loot_records.is_empty());
    }

    /// Failure payload with explicit reason+code: both appear in the broadcast message.
    #[tokio::test]
    async fn failure_with_reason_and_code_embeds_both_in_message() {
        let (registry, db, events) = setup().await;
        let mut rx = events.subscribe();

        let reason = "BitBlt failed -- device context mismatch";
        let code: u32 = 0x0000_0057; // ERROR_INVALID_PARAMETER
        let payload = failure_payload_with(reason, code);

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_ok());
        assert_eq!(result.expect("unwrap"), None);

        let msg = rx.recv().await.expect("should receive error event");
        let AppEvent::AgentResponse(resp) = &msg else {
            panic!("expected AgentResponse, got {msg:?}");
        };
        assert_eq!(resp.info.extra.get("Type").and_then(Value::as_str), Some("Error"));

        let msg_body = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
        assert!(msg_body.contains(reason), "expected reason in message, got: {msg_body}");
        assert!(
            msg_body.contains("0x00000057"),
            "expected hex error code 0x00000057 in message, got: {msg_body}"
        );
        assert!(
            msg_body.contains("ERROR_INVALID_PARAMETER"),
            "expected Win32 constant name ERROR_INVALID_PARAMETER in message, got: {msg_body}"
        );

        // No loot should be stored.
        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert!(loot_records.is_empty());
    }

    /// Empty bytes path (success=1, length=0): broadcasts error, stores no loot.
    #[tokio::test]
    async fn empty_bytes_broadcasts_error_and_stores_no_loot() {
        let (registry, db, events) = setup().await;
        let mut rx = events.subscribe();

        let payload = empty_bytes_payload();

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_ok());
        assert_eq!(result.expect("unwrap"), None);

        // Should receive exactly one error broadcast.
        let msg = rx.recv().await.expect("should receive error event");
        let AppEvent::AgentResponse(resp) = &msg else {
            panic!("expected AgentResponse, got {msg:?}");
        };
        assert_eq!(resp.info.extra.get("Type").and_then(Value::as_str), Some("Error"),);

        // No loot record should be stored.
        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert!(loot_records.is_empty());
    }

    /// azavo 回归：截图成功必须在 agent_responses 落一条紧凑终态行。
    ///
    /// `/agents/{id}/output` 只读 agent_responses 表；历史实现只广播 WS 事件，
    /// 表里永远没有该 task_id 的行，`agent exec --wait` 必然以 exit 5 超时。
    #[tokio::test]
    async fn success_persists_compact_terminal_row_for_output_polling() {
        let (registry, db, events) = setup().await;

        let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let payload = success_payload(&png);

        handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
            .await
            .expect("screenshot callback");

        let rows = db.agent_responses().list_for_agent(AGENT_ID).await.expect("list responses");
        assert_eq!(rows.len(), 1, "success must persist exactly one terminal row");

        let row = &rows[0];
        assert_eq!(row.response_type, "Good");
        assert_eq!(row.task_id.as_deref(), Some("00000042"));
        assert!(
            row.message.starts_with("Screenshot saved: Desktop_"),
            "unexpected message: {}",
            row.message
        );
        assert!(row.output.is_empty(), "compact terminal row must not carry the image payload");

        let extra = row.extra.as_ref().and_then(Value::as_object).expect("extra object");
        assert_eq!(extra.get("MiscType").and_then(Value::as_str), Some("screenshot"));
        assert!(extra.get("LootID").and_then(Value::as_str).is_some());
        // 关键：终态行不得带 Base64 图体，否则 `/output` 会把整张图灌给 CLI。
        assert!(extra.get("MiscData").is_none(), "terminal row must not embed MiscData");
    }

    /// azavo 回归：失败路径同样要落库，CLI 拿到的应是 Error 终态而不是超时。
    #[tokio::test]
    async fn failure_persists_terminal_row_for_output_polling() {
        let (registry, db, events) = setup().await;

        let payload = failure_payload();

        handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
            .await
            .expect("screenshot callback");

        let rows = db.agent_responses().list_for_agent(AGENT_ID).await.expect("list responses");
        assert_eq!(rows.len(), 1, "failure must persist exactly one terminal row");

        let row = &rows[0];
        assert_eq!(row.response_type, "Error");
        assert_eq!(row.task_id.as_deref(), Some("00000042"));
        assert!(
            row.message.contains("GetDC(NULL) failed -- NULL display DC"),
            "unexpected message: {}",
            row.message
        );
    }

    /// Truncated payload (no success field) returns a parse error.
    #[tokio::test]
    async fn truncated_payload_returns_error() {
        let (registry, db, events) = setup().await;

        // Empty payload — cannot even read the success u32.
        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &[]).await;
        assert!(result.is_err());
    }

    /// Truncated payload after success=1 (no bytes field) returns a parse error.
    #[tokio::test]
    async fn truncated_after_success_flag_returns_error() {
        let (registry, db, events) = setup().await;

        // success=1 but no subsequent length-prefixed bytes.
        let payload = 1_u32.to_le_bytes().to_vec();

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_err());

        // No loot should be stored.
        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert!(loot_records.is_empty());
    }

    /// Legacy 4-byte failure payload (success=0 with no extra fields): must
    /// broadcast a generic error and not return `InvalidCallbackPayload`.
    #[tokio::test]
    async fn legacy_failure_payload_broadcasts_generic_error() {
        let (registry, db, events) = setup().await;
        let mut rx = events.subscribe();

        // Oldest Demon builds only send the 4-byte success=0 word.
        let payload = 0_u32.to_le_bytes().to_vec();

        let result =
            handle_screenshot_callback(&registry, &db, &events, AGENT_ID, REQUEST_ID, &payload)
                .await;
        assert!(result.is_ok());
        assert_eq!(result.expect("unwrap"), None);

        // Must still broadcast an error event.
        let msg = rx.recv().await.expect("should receive error event");
        let AppEvent::AgentResponse(resp) = &msg else {
            panic!("expected AgentResponse, got {msg:?}");
        };
        assert_eq!(resp.info.extra.get("Type").and_then(Value::as_str), Some("Error"));

        let msg_body = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
        assert!(
            msg_body.contains("Failed to take a screenshot"),
            "expected generic failure message, got: {msg_body}"
        );

        // No loot should be stored.
        let loot_records = db.loot().list_for_agent(AGENT_ID).await.expect("loot query");
        assert!(loot_records.is_empty());
    }
}
