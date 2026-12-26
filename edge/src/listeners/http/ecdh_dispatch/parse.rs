//! ECDH session payload parsing helpers.

use red_cell_common::demon::{DemonMessage, DemonPackage};

pub(crate) fn parse_ecdh_session_payload(bytes: &[u8]) -> Result<Vec<DemonPackage>, String> {
    DemonMessage::from_bytes(bytes)
        .map(|msg| msg.packages)
        .map_err(|e| format!("DemonMessage parse: {e}"))
}
