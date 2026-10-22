//! Upload subcommand handler for `CommandFs` callbacks.
//!
//! Invoked by `handle_filesystem_callback` in `mod.rs` with an already-
//! positioned `CallbackParser` (subcommand byte consumed).

use tracing::warn;

use crate::database::TransferStatus;
use crate::{AgentRegistry, Database, EventBus};

use super::super::{CallbackParser, CommandDispatchError};
use super::emit_fs_response;

pub(super) async fn handle_upload(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    parser: &mut CallbackParser<'_>,
    agent_id: u32,
    request_id: u32,
) -> Result<(), CommandDispatchError> {
    let size = parser.read_u32("filesystem upload size")?;
    let path = parser.read_utf16("filesystem upload path")?;
    emit_fs_response(
        registry,
        database,
        events,
        agent_id,
        request_id,
        "Info",
        &format!("Uploaded file: {path} ({size} bytes)"),
        std::collections::BTreeMap::new(),
        None,
    )
    .await?;

    // 上传成功回执同时更新传输历史；task id 从 request context 反查。
    // 旧式整包上传没有历史记录，update 返回 0 行属于正常情况。
    if let Some(context) = registry.request_context(agent_id, request_id).await {
        let finished_at = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "unknown".to_owned());
        if let Err(error) = database
            .transfers()
            .update_status_by_task(
                &context.task_id,
                TransferStatus::Success,
                None,
                Some(i64::from(size)),
                Some(&finished_at),
            )
            .await
        {
            warn!(%error, task_id = %context.task_id, "更新上传传输历史失败");
        }
    }
    Ok(())
}
