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

/// 历史积压全量分块读取：超 64 KiB 时按上限切块并推进到精确 `end` 游标。
#[test]
fn read_all_from_chunks_backlog_up_to_end() {
    let mut buffer = OutputBuffer::new();
    let payload = vec![b'A'; READ_CHUNK_MAX_BYTES + 123];
    let end = buffer.append(&payload);
    assert_eq!(end, payload.len() as u64);

    let (chunks, next_cursor) = buffer.read_all_from(0);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), READ_CHUNK_MAX_BYTES);
    assert_eq!(chunks[1].len(), 123);
    assert_eq!(next_cursor, end);

    let (empty, same_cursor) = buffer.read_all_from(next_cursor);
    assert!(empty.is_empty());
    assert_eq!(same_cursor, end);
}

/// `slice_unseen_chunk`：已发送过整块返回 None，部分重叠只截未发尾部，全新块整段返回。
#[test]
fn slice_unseen_chunk_deduplicates_exact_and_partial_overlap() {
    assert_eq!(slice_unseen_chunk(b"hello", 5, 5), None);
    assert_eq!(slice_unseen_chunk(b"hello", 5, 10), None);
    assert_eq!(slice_unseen_chunk(b"hello", 10, 7), Some(&b"llo"[..]));
    assert_eq!(slice_unseen_chunk(b"hello", 10, 5), Some(&b"hello"[..]));
    assert_eq!(slice_unseen_chunk(b"", 10, 0), None);
}

/// T1 回归：建连/认证/开壳单步超时辅助遇到挂死 future 必须在预算内返回 `SSH_TIMEOUT`。
#[tokio::test]
async fn await_open_step_times_out_with_ssh_timeout_code() {
    let err = await_open_step::<(), _>(
        Duration::from_millis(15),
        "连接超时测试",
        std::future::pending::<()>(),
    )
    .await
    .expect_err("挂死 future 必须超时失败");
    assert_eq!(err.code(), SSH_TIMEOUT);
    assert!(err.to_string().contains("连接超时测试"));
}
