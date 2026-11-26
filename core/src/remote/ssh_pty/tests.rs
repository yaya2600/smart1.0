//! `ssh_pty` 的纯逻辑单测：输出窗口裁剪与游标语义、尺寸钳制。不建网络连接。

use super::*;

/// 写满保留窗口后 base 前进到「总量 - 窗口」，旧游标按 base 起返回且单次不超过 64 KiB。
#[test]
fn output_buffer_trims_and_advances_base() {
    let mut buffer = OutputBuffer::new();
    let chunk = vec![7u8; READ_CHUNK_MAX_BYTES];
    let rounds = OUTPUT_RETAIN_BYTES / READ_CHUNK_MAX_BYTES + 1;
    for _ in 0..rounds {
        buffer.append(&chunk);
    }
    let total = rounds * READ_CHUNK_MAX_BYTES;
    assert_eq!(buffer.end, total as u64);
    assert_eq!(buffer.base, (total - OUTPUT_RETAIN_BYTES) as u64);

    // 游标已落后于窗口起点：从 base 起返回，next_cursor 跟着前进但单次不超过 64 KiB。
    let (bytes, next_cursor) = buffer.read_from(0);
    assert_eq!(bytes.len(), READ_CHUNK_MAX_BYTES);
    assert_eq!(next_cursor, buffer.base + READ_CHUNK_MAX_BYTES as u64);
}

/// 游标超前（会话被重建过）时返回空，并把游标拉回 end 重新对齐。
#[test]
fn read_from_ahead_cursor_returns_empty() {
    let mut buffer = OutputBuffer::new();
    buffer.append(b"hello");
    let (bytes, next_cursor) = buffer.read_from(1_000);
    assert!(bytes.is_empty());
    assert_eq!(next_cursor, 5);
}

/// 游标落在窗口内时只返回尾部；读到 end 之后再读仍是空、游标不动。
#[test]
fn read_from_partial_window_returns_tail_only() {
    let mut buffer = OutputBuffer::new();
    buffer.append(b"0123456789");
    assert_eq!(buffer.read_from(4), (b"456789".to_vec(), 10));
    assert_eq!(buffer.read_from(10), (Vec::new(), 10));
}

/// 尺寸钳制：0 抬到下界，正常值原样保留，超大值压到上界。
#[test]
fn clamp_dimension_clamps_edges() {
    assert_eq!(clamp_dimension(0), PTY_MIN_DIMENSION);
    assert_eq!(clamp_dimension(80), 80);
    assert_eq!(clamp_dimension(PTY_MAX_DIMENSION + 1), PTY_MAX_DIMENSION);
}

/// 死会话保留期判定：活着（None）永不过期；差一秒不算；正好到期即算。
#[test]
fn dead_session_expired_checks_retention_boundary() {
    assert!(!dead_session_expired(None, DEAD_SESSION_RETENTION));
    assert!(!dead_session_expired(
        Some(DEAD_SESSION_RETENTION - Duration::from_secs(1)),
        DEAD_SESSION_RETENTION
    ));
    assert!(dead_session_expired(Some(DEAD_SESSION_RETENTION), DEAD_SESSION_RETENTION));
    assert!(dead_session_expired(
        Some(DEAD_SESSION_RETENTION + Duration::from_secs(1)),
        DEAD_SESSION_RETENTION
    ));
}
