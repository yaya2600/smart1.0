//! Upload subcommand handler for `CommandFs` callbacks.
//!
//! Invoked by `handle_filesystem_callback` in `mod.rs` with an already-
//! positioned `CallbackParser` (subcommand byte consumed).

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
    Ok(())
}
