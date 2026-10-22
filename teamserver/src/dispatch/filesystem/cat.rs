//! Cat subcommand handler for `CommandFs` callbacks.
//!
//! Invoked by `handle_filesystem_callback` in `mod.rs` with an already-
//! positioned `CallbackParser` (subcommand byte consumed).

use crate::{AgentRegistry, Database, EventBus};

use super::super::{CallbackParser, CommandDispatchError};
use super::emit_fs_response;

pub(super) async fn handle_cat(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    parser: &mut CallbackParser<'_>,
    agent_id: u32,
    request_id: u32,
) -> Result<(), CommandDispatchError> {
    let path = parser.read_utf16("filesystem cat path")?;
    let success = parser.read_bool("filesystem cat success")?;
    let output = parser.read_string("filesystem cat output")?;
    let (kind, message) = if success {
        ("Info", format!("File content of {path} ({}):", output.len()))
    } else {
        ("Error", format!("Failed to read file: {path}"))
    };
    emit_fs_response(
        registry,
        database,
        events,
        agent_id,
        request_id,
        kind,
        &message,
        std::collections::BTreeMap::new(),
        if success { Some(output) } else { None },
    )
    .await?;
    Ok(())
}
