use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::agent_events::agent_mark_event;
use crate::agent_metadata::parse_ecdh_agent_metadata;
use crate::{AgentRegistry, Database, EventBus, TeamserverError};

use super::super::CommandDispatchError;
use red_cell_common::demon::DemonCommand;

/// Handle a `COMMAND_CHECKIN` callback from an agent.
///
/// Empty payloads refresh `last_call_in` only (heartbeat).  Non-empty payloads
/// carry the same ECDH metadata layout used during registration; the parsed
/// fields refresh the persisted agent record.  Returns `Ok(None)` — checkin
/// callbacks carry no response payload.
pub async fn handle_checkin(
    registry: &AgentRegistry,
    events: &EventBus,
    _database: &Database,
    agent_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let now = OffsetDateTime::now_utc();
    let timestamp = now.format(&Rfc3339)?;
    let existing =
        registry.get(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?;
    let agent = if payload.is_empty() {
        registry.set_last_call_in(agent_id, timestamp).await?
    } else {
        let (parsed, _seq_protected) =
            parse_ecdh_agent_metadata(payload, &existing.external_ip, now).map_err(|error| {
                CommandDispatchError::InvalidCallbackPayload {
                    command_id: u32::from(DemonCommand::CommandCheckin),
                    message: format!("invalid CHECKIN metadata: {error}"),
                }
            })?;
        if parsed.agent_id != agent_id {
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: u32::from(DemonCommand::CommandCheckin),
                message: format!(
                    "checkin agent id mismatch: expected 0x{agent_id:08X}, got 0x{:08X}",
                    parsed.agent_id
                ),
            });
        }
        let mut updated = parsed;
        updated.first_call_in = existing.first_call_in;
        updated.note = existing.note;
        updated.external_ip = existing.external_ip;
        updated.last_call_in = timestamp;
        registry.update_agent(updated).await?;
        registry.get(agent_id).await.ok_or(TeamserverError::AgentNotFound { agent_id })?
    };
    events.broadcast(agent_mark_event(&agent));
    Ok(None)
}
