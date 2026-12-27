mod handler;

pub(super) use handler::handle_checkin;

/// Decode the 32-bit working-hours bitmask from a Demon payload.
///
/// Returns `None` when `raw` is zero (no restriction) and `Some(i32)` otherwise,
/// preserving the high bit exactly as transmitted in the protocol.
pub fn decode_working_hours(raw: u32) -> Option<i32> {
    // Preserve the 32-bit protocol bitmask exactly, including the high bit.
    (raw != 0).then_some(i32::from_be_bytes(raw.to_be_bytes()))
}

#[cfg(test)]
mod tests;
