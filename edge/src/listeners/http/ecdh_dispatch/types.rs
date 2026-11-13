//! Shared ECDH dispatch types.

/// Replay-protection window: registration packets older or newer than this are rejected.
pub(crate) const ECDH_REPLAY_WINDOW_SECS: u64 = 300;

/// Result of processing an ECDH packet.
#[derive(Debug)]
pub(crate) struct EcdhResponse {
    pub(crate) payload: Vec<u8>,
    /// Agent ID resolved during ECDH handling, used to write the callback
    /// exchange into the in-memory packet ring.
    pub(crate) agent_id: u32,
}

/// Outcome of an ECDH packet dispatch attempt.
///
/// Distinguishes "successfully handled" from "not an ECDH packet, try Archon".
/// All variants live on the `Ok` side because they are routine runtime
/// outcomes rather than listener errors.
#[derive(Debug)]
pub(crate) enum EcdhOutcome {
    /// Packet was handled end-to-end; `payload` is the body to return.
    Handled(EcdhResponse),
    /// Body is not an ECDH packet — caller should fall through to the Archon
    /// handler.
    NotEcdh,
    /// Packet was positively identified as an ECDH registration but rejected
    /// (replay detected or replay-DB error). The helper has already emitted a
    /// structured log line; the caller must short-circuit with a fake 404 and
    /// MUST NOT fall through to the Archon/Demon transport path.
    HandledReject,
}
