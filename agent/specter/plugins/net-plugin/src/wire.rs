//! Little-endian payload helpers for the token plugin.

/// Parse a `u32` in little-endian byte order.
pub(crate) fn parse_u32_le(buf: &[u8], offset: &mut usize) -> Result<u32, &'static str> {
    if buf.len() < *offset + 4 {
        return Err("buffer too short for u32 LE");
    }
    let value = u32::from_le_bytes(
        buf[*offset..*offset + 4].try_into().map_err(|_| "slice-to-array conversion failed")?,
    );
    *offset += 4;
    Ok(value)
}

/// Parse a length-prefixed byte slice: `[u32 LE length][bytes...]`.
pub(crate) fn parse_bytes_le(buf: &[u8], offset: &mut usize) -> Result<Vec<u8>, &'static str> {
    let len = parse_u32_le(buf, offset)? as usize;
    let end = (*offset).checked_add(len).ok_or("length overflow")?;
    if buf.len() < end {
        return Err("buffer too short for payload bytes");
    }
    let bytes = buf[*offset..end].to_vec();
    *offset = end;
    Ok(bytes)
}

/// Decode a UTF-16LE byte slice to a `String`, stripping trailing NULs.
pub(crate) fn decode_utf16le_null(bytes: &[u8]) -> String {
    let words: Vec<u16> =
        bytes.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
    String::from_utf16_lossy(&words).trim_end_matches('\0').to_string()
}

/// Append a `u32` in little-endian byte order.
pub(crate) fn write_u32_le(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

/// Append a length-prefixed byte slice: `[u32 LE length][bytes...]`.
pub(crate) fn write_bytes_le(buf: &mut Vec<u8>, data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(data);
}

/// Append UTF-16LE with a NUL terminator and a byte-length prefix.
pub(crate) fn write_utf16le(buf: &mut Vec<u8>, text: &str) {
    let encoded: Vec<u8> =
        text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    write_bytes_le(buf, &encoded);
}
