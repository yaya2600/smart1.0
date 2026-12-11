//! Demon body buffering, magic pre-check, and transport classification.

use std::time::Duration;

use axum::body::{Body, Bytes};
use red_cell_common::crypto::ecdh::CONNECTION_ID_LEN;
use red_cell_common::demon::{ArchonHeader, DEMON_MAGIC_VALUE, DemonHeader};
use tokio::time::{Instant, timeout};
use tracing::debug;

use smartlink_core::database::EcdhRepository;

pub(crate) const MINIMUM_DEMON_CALLBACK_BYTES: usize = DemonHeader::SERIALIZED_LEN + 8;

/// Minimum bytes buffered before the non-legacy shape precheck fires.
///
/// Equals the full Archon header length (size | agent_id | magic = 12 bytes).
/// For **`legacy_mode = false`**, once these bytes are available the declared
/// Archon frame length (`4 + size` with `size` from the first four bytes) is
/// used as a streaming cap whenever it is at least this many bytes, so garbage
/// that claims a short frame cannot drive buffering up to the global agent
/// message cap (`smartlink_core::MAX_AGENT_MESSAGE_LEN`).
pub(crate) const NONLEGACY_PRECHECK_HEADER_LEN: usize = ArchonHeader::SERIALIZED_LEN; // 12

/// Pre-auth buffer ceiling for unauthenticated non-legacy (ECDH-shaped) traffic.
///
/// Applied when the first four bytes of a non-legacy body cannot be interpreted
/// as a valid in-range Archon declared-length (i.e. they claim a frame larger
/// than `max_len` or smaller than [`NONLEGACY_PRECHECK_HEADER_LEN`]).  The
/// overwhelming majority (~97.6 %) of ECDH registration and session packets hit
/// this path because their leading bytes are uniformly random X25519
/// key/connection-id material, which almost always encodes an Archon size well
/// above 100 MiB.  Without an explicit cap the fallback was `max_len`
/// (100 MiB), letting unauthenticated clients with X25519-prefixed bodies force
/// 100 MiB per-request allocations — a pre-auth memory DoS.
///
/// Legitimate ECDH traffic is orders of magnitude smaller (registration ≤ a few
/// KiB, session ≤ a few MiB for typical payloads), so 4 MiB is an ample bound.
pub(crate) const MAX_NONLEGACY_PREAUTH_BODY_LEN: usize = 4 * 1024 * 1024; // 4 MiB

/// ECDH 会话查询上限：数据库卡住时不能让请求体预检无限等待。
///
/// 该查询发生在申请传输租约之前。若它挂起，读协程既不会释放租约也不会超时，
/// 半开连接问题会以另一种形式复现。5 秒足够覆盖正常的 SQLite 查询。
pub(crate) const ECDH_SESSION_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// 请求体读取的空闲上限：超过这么久没有收到任何数据帧就放弃。
///
/// 半开连接（对端掉线但不发 FIN/RST）会让读协程无限期停在 `body.frame()`，
/// 它持有的传输租约也就一直抑制活性巡检，使代理永远显示 Active。30 秒没有
/// 任何字节，只可能是对端已经不在了，正常移动网络也不会沉默这么久。
pub(crate) const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// 估算整包期限时假设的最低对端上行速率。
///
/// 16 KiB/s 已低于常见的 2G/弱网实际上行，取它作为下限可以保证“按最大包体
/// 估算出的期限”不会把正常的慢速上传误杀。
const BODY_MIN_THROUGHPUT_BYTES_PER_SEC: u64 = 16 * 1024;

/// 整包期限下限：再小的包也至少给 2 分钟。
const BODY_TRANSFER_TIMEOUT_FLOOR: Duration = Duration::from_secs(120);

/// 整包期限上限：单个请求最多占用读协程 30 分钟。
///
/// 必须小于 [`smartlink_core::agents::TRANSFER_LEASE_MAX_AGE`]，否则正常大包读到末尾时
/// 租约已被判定过期，活性巡检可能在中途清掉会话。
const BODY_TRANSFER_TIMEOUT_CEILING: Duration = Duration::from_secs(30 * 60);

// 编译期保证：整包读取期限必须短于租约最长有效期，否则正常大包读到一半就会
// 被巡检判定为过期，反而清掉仍在使用的会话。
const _: () = assert!(
    BODY_TRANSFER_TIMEOUT_CEILING.as_secs()
        < smartlink_core::agents::TRANSFER_LEASE_MAX_AGE.as_secs()
);

/// 按最大可能包体估算整包读取期限：包越大允许越久，但始终落在上下限之间。
///
/// 上限存在的意义是防止对端以“每秒一个字节”的节奏滴灌，让空闲超时永不触发、
/// 总时长却无限延长——那等于把租约变成了永久豁免。
pub(crate) fn body_read_timeout(max_len: usize) -> Duration {
    let estimated_secs = (max_len as u64).div_ceil(BODY_MIN_THROUGHPUT_BYTES_PER_SEC);
    let clamped = estimated_secs
        .clamp(BODY_TRANSFER_TIMEOUT_FLOOR.as_secs(), BODY_TRANSFER_TIMEOUT_CEILING.as_secs());
    Duration::from_secs(clamped)
}

/// Buffers an HTTP request body while performing an early pre-screen on the
/// Demon transport magic value.
///
/// The `legacy_mode` flag controls how the magic check is applied:
///
/// - **`legacy_mode = true`** (Demon listeners): bytes 4–7 of the Demon wire
///   format carry the fixed magic `0xDEADBEEF`.  The body is accepted only if
///   those bytes match; anything else is rejected immediately after the first
///   8 bytes have been buffered, limiting per-connection allocation to a single
///   network chunk (~16 KiB).
///
/// - **`legacy_mode = false`** (new-protocol listeners): bytes 4–7 are the
///   Archon `agent_id` (not fixed) and bytes 8–11 are the per-build magic, so
///   there is no fixed prefix to compare against like legacy Demon.  After
///   [`NONLEGACY_PRECHECK_HEADER_LEN`] bytes, the Archon `size` field is
///   interpreted as an **exclusive** total byte count (`4 + size`, matching
///   [`ArchonEnvelope::from_bytes`]): further buffering is capped to that value
///   (and never beyond `max_len`).  If `4 + size` is below 12, or **strictly
///   exceeds** `max_len`, the prefix is ECDH-shaped (random key/id material)
///   and buffering is limited to [`MAX_NONLEGACY_PREAUTH_BODY_LEN`] — unless
///   `ecdh_db` is provided and the first 16 bytes match a known session
///   `connection_id`, in which case `max_len` is used (allowing large
///   screenshot/file-transfer callbacks from authenticated sessions).
///
/// The `ecdh_db` parameter, when `Some`, is used to perform a lightweight
/// session-existence check on the connection_id extracted from the first 16
/// bytes.  Pass `None` for legacy callers or when no DB is available.
///
/// Returns `None` if the body exceeds `max_len`, contains a read error, or
/// fails the appropriate magic check.
/// 读取完成的请求体与可选的大包传输租约。
pub(crate) struct CollectedBody {
    /// 完整请求体。
    pub(crate) bytes: Bytes,
    /// 已知 ECDH 会话的大包传输租约；调用方必须持有到请求处理结束。
    pub(crate) transfer_lease: Option<smartlink_core::agents::TransferLease>,
}

#[cfg(test)]
pub(crate) async fn collect_body_with_magic_precheck(
    body: Body,
    max_len: usize,
    ecdh_db: Option<&EcdhRepository>,
) -> Option<Bytes> {
    collect_body_inner(body, max_len, ecdh_db, None).await.map(|collected| collected.bytes)
}

/// 与 [`collect_body_with_magic_precheck`] 相同，但为已知 ECDH 会话的大包
/// 申请活性租约，由调用方持有到本轮请求处理结束。
pub(crate) async fn collect_body_with_magic_precheck_and_lease(
    body: Body,
    max_len: usize,
    ecdh_db: Option<&EcdhRepository>,
    registry: &smartlink_core::AgentRegistry,
) -> Option<CollectedBody> {
    collect_body_inner(body, max_len, ecdh_db, Some(registry)).await
}

async fn collect_body_inner(
    body: Body,
    max_len: usize,
    ecdh_db: Option<&EcdhRepository>,
    registry: Option<&smartlink_core::AgentRegistry>,
) -> Option<CollectedBody> {
    collect_body_with_limits(
        body,
        max_len,
        ecdh_db,
        registry,
        BODY_IDLE_TIMEOUT,
        body_read_timeout(max_len),
    )
    .await
}

/// [`collect_body_inner`] 的实际实现：显式接收空闲与整包期限，便于用毫秒级
/// 参数做“半开连接会释放租约”的单元测试。
async fn collect_body_with_limits(
    mut body: Body,
    max_len: usize,
    ecdh_db: Option<&EcdhRepository>,
    registry: Option<&smartlink_core::AgentRegistry>,
    idle_timeout: Duration,
    total_timeout: Duration,
) -> Option<CollectedBody> {
    use http_body_util::BodyExt as _;

    // 统一按 12 字节 Archon/ECDH 头部阈值触发预检，不再支持旧版 Demon 8 字节 `0xDEADBEEF` 分支。
    let precheck_threshold = NONLEGACY_PRECHECK_HEADER_LEN;

    let mut buf: Vec<u8> = Vec::new();
    let mut magic_checked = false;
    let mut effective_max = max_len;
    // 已知 ECDH 会话的大包传输租约；函数返回后由调用方继续持有。
    let mut transfer_lease: Option<smartlink_core::agents::TransferLease> = None;

    // 整包期限从开始读取计时：空闲超时只拦“完全没数据”，慢速滴灌要靠它兜底。
    let deadline = Instant::now() + total_timeout;

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            debug!(max_len, "request body read exceeded total transfer deadline; aborting");
            return None;
        }
        // 取两者较小值：半开连接等 30 秒就放弃，慢速连接仍受整包期限约束。
        let wait = remaining.min(idle_timeout);
        let frame = match timeout(wait, body.frame()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(error))) => {
                debug!(%error, "request body read failed");
                return None;
            }
            Ok(None) => break,
            Err(_) => {
                debug!(
                    max_len,
                    wait = ?wait,
                    "request body read stalled; aborting to release the transfer lease"
                );
                return None;
            }
        };
        let Ok(data) = frame.into_data() else {
            // Trailers and other non-data frames are skipped.
            continue;
        };
        let data = data.as_ref();
        let next_len = buf.len().checked_add(data.len())?;

        if magic_checked {
            if next_len > effective_max || next_len > max_len {
                return None;
            }
            buf.extend_from_slice(data);
            continue;
        }

        if next_len < precheck_threshold {
            if next_len > max_len {
                return None;
            }
            buf.extend_from_slice(data);
            continue;
        }

        if buf.len() < precheck_threshold {
            // First frame that crosses the threshold: peek the fixed header
            // and apply the non-legacy Archon declared-length cap **before**
            // accepting bodies larger than the claimed frame (or rejecting
            // invalid legacy magic) without buffering the overrun in `buf`.
            let mut hdr = [0_u8; NONLEGACY_PRECHECK_HEADER_LEN];
            hdr[..buf.len()].copy_from_slice(&buf);
            let from_data = precheck_threshold - buf.len();
            let hdr_tail = hdr.get_mut(buf.len()..precheck_threshold)?;
            hdr_tail.copy_from_slice(data.get(..from_data)?);

            let declared = u32::from_be_bytes(hdr[0..4].try_into().ok()?);
            let archon_claim = 4usize.checked_add(declared as usize)?;
            effective_max = if archon_claim < NONLEGACY_PRECHECK_HEADER_LEN
                || archon_claim > max_len
            {
                // ECDH-shaped traffic: first 4 bytes are random key/id
                // material, not an Archon declared-length.  For known
                // sessions (connection_id in DB) allow up to max_len so
                // large screenshots/file-transfers pass through.  For
                // unauthenticated traffic, cap at the pre-auth DoS limit.
                if let Some(db) = ecdh_db {
                    // Extract 16-byte connection_id candidate from the
                    // buffered header (12 bytes) plus the start of `data`.
                    let mut cid = [0u8; CONNECTION_ID_LEN];
                    cid[..NONLEGACY_PRECHECK_HEADER_LEN]
                        .copy_from_slice(&hdr[..NONLEGACY_PRECHECK_HEADER_LEN]);
                    let extra = CONNECTION_ID_LEN - NONLEGACY_PRECHECK_HEADER_LEN;
                    if let Some(tail) = data.get(from_data..from_data + extra) {
                        cid[NONLEGACY_PRECHECK_HEADER_LEN..].copy_from_slice(tail);
                        let mut known_agent_id = None;
                        let mut authenticated = false;
                        if registry.is_some() {
                            // 一次查询同时拿到 agent_id 和会话密钥，既完成
                            // 认证判定，也为在途大包申请活性租约。
                            match timeout(ECDH_SESSION_LOOKUP_TIMEOUT, db.lookup_session(&cid))
                                .await
                            {
                                Ok(Ok(Some((agent_id, _session_key)))) => {
                                    known_agent_id = Some(agent_id);
                                    authenticated = true;
                                }
                                Ok(Ok(None)) => {}
                                Ok(Err(error)) => {
                                    debug!(%error, "ECDH session lookup failed during body precheck");
                                }
                                Err(_) => {
                                    debug!(
                                        timeout = ?ECDH_SESSION_LOOKUP_TIMEOUT,
                                        "ECDH session lookup timed out during body precheck"
                                    );
                                }
                            }
                        } else {
                            match timeout(ECDH_SESSION_LOOKUP_TIMEOUT, db.session_exists(&cid))
                                .await
                            {
                                Ok(true) => authenticated = true,
                                Ok(false) => {}
                                Err(_) => {
                                    debug!(
                                        timeout = ?ECDH_SESSION_LOOKUP_TIMEOUT,
                                        "ECDH session existence check timed out during body precheck"
                                    );
                                }
                            }
                        }
                        if authenticated {
                            if let (Some(registry), Some(agent_id)) = (registry, known_agent_id) {
                                transfer_lease = Some(registry.begin_transfer(agent_id));
                            }
                            max_len
                        } else {
                            MAX_NONLEGACY_PREAUTH_BODY_LEN.min(max_len)
                        }
                    } else {
                        MAX_NONLEGACY_PREAUTH_BODY_LEN.min(max_len)
                    }
                } else {
                    MAX_NONLEGACY_PREAUTH_BODY_LEN.min(max_len)
                }
            } else {
                archon_claim
            };

            if next_len > effective_max || next_len > max_len {
                return None;
            }
            buf.extend_from_slice(data);
            magic_checked = true;
            continue;
        }

        // Unreachable unless `precheck_threshold == 0` (it is not).
        return None;
    }

    // Bodies shorter than 8 (legacy) or 12 (non-legacy) bytes cannot carry
    // a valid header.
    if !magic_checked {
        return None;
    }

    Some(CollectedBody { bytes: Bytes::from(buf), transfer_lease })
}

/// Validate an Archon/ECDH callback body (header layout: size | agent_id | magic=random).
///
/// Rejects any body shorter than the minimum callback envelope or carrying the
/// legacy Demon `0xDEADBEEF` fingerprint at the Archon magic position (bytes 8–11).
pub(crate) fn is_valid_archon_callback_request(body: &[u8]) -> bool {
    if body.len() < MINIMUM_DEMON_CALLBACK_BYTES {
        return false;
    }
    // Reject any packet with the Demon fingerprint at the magic position (bytes 8-11).
    body[8..12] != DEMON_MAGIC_VALUE.to_be_bytes()
}

#[cfg(test)]
mod tests {
    use red_cell_common::crypto::ecdh::{
        ECDH_REG_MIN_LEN, ListenerKeypair, build_registration_packet_from_parts,
    };
    use red_cell_common::demon::{ArchonEnvelope, DemonCommand};

    use super::*;
    use smartlink_core::MAX_AGENT_MESSAGE_LEN;

    /// Build a minimal DEMON_INIT payload (command_id + request_id + 1 extra byte).
    fn demon_init_payload() -> Vec<u8> {
        let command_id: u32 = u32::from(DemonCommand::DemonInit);
        let mut p = Vec::with_capacity(9);
        p.extend_from_slice(&command_id.to_be_bytes());
        p.extend_from_slice(&0_u32.to_be_bytes()); // request_id
        p.push(0xFF); // non-empty → Init (not Reconnect)
        p
    }

    // ── collect_body_with_magic_precheck — DEADBEEF collision regression ───

    fn make_body(bytes: Vec<u8>) -> Body {
        Body::from(Bytes::from(bytes))
    }

    /// Archon packet whose agent_id == 0xDEADBEEF must NOT be rejected by the precheck.
    #[tokio::test]
    async fn archon_agent_id_deadbeef_passes_precheck() {
        let envelope = ArchonEnvelope::new(0xDEAD_BEEF, 0xCAFE_BABE, demon_init_payload()).unwrap();
        let raw = envelope.to_bytes();
        assert_eq!(&raw[4..8], &0xDEAD_BEEFu32.to_be_bytes());

        let result = collect_body_with_magic_precheck(make_body(raw), usize::MAX, None).await;
        assert!(result.is_some(), "Archon packet with agent_id=0xDEADBEEF must pass the precheck");
    }

    /// ECDH packet whose connection_id bytes equal 0xDEADBEEF must pass the precheck.
    #[tokio::test]
    async fn ecdh_packet_deadbeef_collision_passes_precheck() {
        let mut raw = vec![0u8; 32];
        raw[4..8].copy_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
        let result = collect_body_with_magic_precheck(make_body(raw), usize::MAX, None).await;
        assert!(
            result.is_some(),
            "ECDH packet with connection_id[4..8]=0xDEADBEEF must pass the precheck"
        );

        let mut raw2 = vec![0u8; 32];
        raw2[8..12].copy_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
        let result2 = collect_body_with_magic_precheck(make_body(raw2), usize::MAX, None).await;
        assert!(
            result2.is_some(),
            "ECDH packet with connection_id[8..12]=0xDEADBEEF must pass the precheck"
        );
    }

    /// Bodies shorter than 12 bytes must be rejected.
    #[tokio::test]
    async fn short_body_rejected() {
        for len in [0, 7, 8, 9, 10, 11] {
            let result =
                collect_body_with_magic_precheck(make_body(vec![0u8; len]), usize::MAX, None).await;
            assert!(result.is_none(), "body of {len} bytes must be rejected");
        }
    }

    /// A body whose bytes 8–11 equal DEMON_MAGIC_VALUE passes precheck (downstream classifies).
    #[tokio::test]
    async fn nonlegacy_deadbeef_at_archon_magic_position_passes_precheck() {
        let mut raw = vec![0u8; 1024];
        raw[8..12].copy_from_slice(&DEMON_MAGIC_VALUE.to_be_bytes());

        let result = collect_body_with_magic_precheck(make_body(raw), usize::MAX, None).await;
        assert!(
            result.is_some(),
            "precheck must not reject on bytes 8–11; downstream handles classification"
        );
    }

    /// max_len is enforced during streaming precheck.
    #[tokio::test]
    async fn nonlegacy_body_exceeding_max_len_rejected() {
        use axum::body::Body;
        use futures_util::stream;

        let stream = stream::iter([
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(vec![
                0u8;
                NONLEGACY_PRECHECK_HEADER_LEN
            ])),
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(vec![0xABu8; 4096])),
        ]);
        let body = Body::from_stream(stream);

        let result =
            collect_body_with_magic_precheck(body, NONLEGACY_PRECHECK_HEADER_LEN, None).await;
        assert!(result.is_none(), "body exceeding max_len must be rejected");
    }

    /// Regression: declared Archon frame length smaller than streamed bytes must be rejected.
    #[tokio::test]
    async fn nonlegacy_rejects_oversize_stream_against_archon_declared_total() {
        use axum::body::Body;
        use futures_util::stream;

        let mut hdr = vec![0u8; 12];
        hdr[0..4].copy_from_slice(&96u32.to_be_bytes());
        let stream = stream::iter([
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(hdr)),
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(vec![0xABu8; 500])),
        ]);
        let result =
            collect_body_with_magic_precheck(Body::from_stream(stream), usize::MAX, None).await;
        assert!(result.is_none());
    }

    /// Unauthenticated ECDH-shaped bodies exceeding MAX_NONLEGACY_PREAUTH_BODY_LEN are capped.
    #[tokio::test]
    async fn nonlegacy_ecdh_shaped_body_rejected_when_over_preauth_limit() {
        use axum::body::Body;
        use futures_util::stream;

        let mut hdr = vec![0u8; NONLEGACY_PRECHECK_HEADER_LEN];
        let declared = MAX_AGENT_MESSAGE_LEN as u32;
        hdr[0..4].copy_from_slice(&declared.to_be_bytes());

        let stream = stream::iter([
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(hdr)),
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(vec![
                0u8;
                MAX_NONLEGACY_PREAUTH_BODY_LEN
            ])),
        ]);

        let result = collect_body_with_magic_precheck(
            Body::from_stream(stream),
            MAX_AGENT_MESSAGE_LEN,
            None,
        )
        .await;
        assert!(
            result.is_none(),
            "ECDH-shaped body exceeding MAX_NONLEGACY_PREAUTH_BODY_LEN must be rejected before auth"
        );
    }

    /// Regression (smartlink-5jut2): ECDH registration starts with a 32-byte X25519 pubkey;
    /// the first four bytes are uniformly random. Interpreting them as a big-endian Archon
    /// `size` field usually yields `4 + size > MAX_AGENT_MESSAGE_LEN`, which falls back to
    /// `MAX_NONLEGACY_PREAUTH_BODY_LEN` as the effective cap.  The actual registration packet
    /// is orders of magnitude smaller, so it must still pass through.
    #[tokio::test]
    async fn nonlegacy_ecdh_registration_passes_precheck_when_pubkey_prefix_mimics_huge_archon_len()
    {
        let kp =
            ListenerKeypair::from_bytes(core::array::from_fn(|i| 0xA1u8.wrapping_add(i as u8)));
        let base_ephemeral = core::array::from_fn(|i| 0xB2u8.wrapping_add(i as u8));

        let mut chosen = None;
        for tweak in 0u32..65_536 {
            let mut ephemeral = base_ephemeral;
            ephemeral[0..4].copy_from_slice(&tweak.to_le_bytes());
            let Ok((pkt, _session_key)) = build_registration_packet_from_parts(
                &kp.public_bytes,
                ephemeral,
                1_700_000_000,
                b"reg-meta",
            ) else {
                continue;
            };
            let declared = u32::from_be_bytes(pkt[..4].try_into().unwrap());
            let Some(archon_claim) = 4usize.checked_add(declared as usize) else {
                continue;
            };
            if archon_claim > MAX_AGENT_MESSAGE_LEN {
                chosen = Some(pkt);
                break;
            }
        }

        let packet = chosen.expect(
            "expected some ephemeral key to yield a pubkey whose first 4 bytes imply archon_claim > max_len",
        );
        assert!(
            packet.len() >= ECDH_REG_MIN_LEN,
            "fixture must be a plausible registration packet"
        );

        let result =
            collect_body_with_magic_precheck(make_body(packet), MAX_AGENT_MESSAGE_LEN, None).await;
        assert!(
            result.is_some(),
            "ECDH registration must not be rejected during body precheck when Archon length heuristic is ambiguous"
        );
    }

    // ── regression: smartlink-srqgo — large ECDH session bodies ───────────

    /// A >4 MiB body with a known session connection_id must pass the precheck
    /// when an `EcdhRepository` is provided and the session exists in the DB.
    #[tokio::test]
    async fn large_ecdh_session_body_passes_precheck_when_session_exists() {
        use red_cell_common::crypto::ecdh::ConnectionId;
        use smartlink_core::Database;

        let db = Database::connect_in_memory().await.expect("in-memory db");
        let ecdh_repo = db.ecdh();

        // Construct a connection_id whose first 4 bytes trigger the ECDH path
        // (archon_claim > max_len).
        let mut cid_bytes = [0xAAu8; CONNECTION_ID_LEN];
        cid_bytes[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        let conn_id = ConnectionId(cid_bytes);

        ecdh_repo.store_session(&conn_id, 0xAAAA_0001, &[0x42u8; 32]).await.expect("store session");

        // Build a body > 4 MiB whose first 16 bytes are the known connection_id.
        let body_len = MAX_NONLEGACY_PREAUTH_BODY_LEN + 1024;
        let mut raw = vec![0xCCu8; body_len];
        raw[..CONNECTION_ID_LEN].copy_from_slice(&conn_id.0);

        let result = collect_body_with_magic_precheck(
            make_body(raw.clone()),
            MAX_AGENT_MESSAGE_LEN,
            Some(&ecdh_repo),
        )
        .await;
        assert_eq!(
            result.as_deref(),
            Some(raw.as_slice()),
            "body >4 MiB with known session connection_id must be accepted"
        );
    }

    /// 已知 ECDH 会话的大包在预检阶段必须申请活性租约，覆盖整个上传窗口。
    #[tokio::test]
    async fn large_ecdh_session_body_acquires_transfer_lease() {
        use red_cell_common::crypto::ecdh::ConnectionId;
        use smartlink_core::AgentRegistry;
        use smartlink_core::Database;

        let db = Database::connect_in_memory().await.expect("in-memory db");
        let ecdh_repo = db.ecdh();
        let registry = AgentRegistry::new(db.clone());

        let mut cid_bytes = [0xBBu8; CONNECTION_ID_LEN];
        cid_bytes[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        let conn_id = ConnectionId(cid_bytes);
        ecdh_repo.store_session(&conn_id, 0xAAAA_0002, &[0x43u8; 32]).await.expect("store session");

        let body_len = MAX_NONLEGACY_PREAUTH_BODY_LEN + 1024;
        let mut raw = vec![0xDDu8; body_len];
        raw[..CONNECTION_ID_LEN].copy_from_slice(&conn_id.0);

        let collected = collect_body_with_magic_precheck_and_lease(
            make_body(raw),
            MAX_AGENT_MESSAGE_LEN,
            Some(&ecdh_repo),
            &registry,
        )
        .await
        .expect("body of a known ECDH session must pass precheck");
        assert!(registry.has_active_transfer(0xAAAA_0002));
        assert!(collected.transfer_lease.is_some());

        drop(collected);
        assert!(!registry.has_active_transfer(0xAAAA_0002));
    }

    /// A >4 MiB ECDH-shaped body with an UNKNOWN connection_id must still be
    /// rejected at the pre-auth 4 MiB cap even when an EcdhRepository is provided.
    #[tokio::test]
    async fn large_ecdh_body_rejected_when_session_unknown() {
        use smartlink_core::Database;

        let db = Database::connect_in_memory().await.expect("in-memory db");
        let ecdh_repo = db.ecdh();

        // Construct a connection_id whose first 4 bytes (interpreted as
        // big-endian u32) guarantee archon_claim > MAX_AGENT_MESSAGE_LEN,
        // ensuring the ECDH fallback path is taken.
        let body_len = MAX_NONLEGACY_PREAUTH_BODY_LEN + 1024;
        let mut raw = vec![0xCCu8; body_len];
        // Set first 4 bytes to 0xFFFFFFFF → archon_claim = 4 + 0xFFFFFFFF > max_len
        raw[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());

        let result = collect_body_with_magic_precheck(
            make_body(raw),
            MAX_AGENT_MESSAGE_LEN,
            Some(&ecdh_repo),
        )
        .await;
        assert!(
            result.is_none(),
            "body >4 MiB with unknown connection_id must be rejected (pre-auth DoS cap)"
        );
    }

    /// Verify the large screenshot callback path: a body carrying a full 10 MiB
    /// screenshot with a valid session connection_id passes the precheck.
    #[tokio::test]
    async fn screenshot_sized_ecdh_session_body_passes_precheck() {
        use red_cell_common::crypto::ecdh::ConnectionId;
        use smartlink_core::Database;

        let db = Database::connect_in_memory().await.expect("in-memory db");
        let ecdh_repo = db.ecdh();

        // First 4 bytes trigger the ECDH path.
        let mut cid_bytes = [0xBBu8; CONNECTION_ID_LEN];
        cid_bytes[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        let conn_id = ConnectionId(cid_bytes);

        ecdh_repo.store_session(&conn_id, 0xBBBB_0002, &[0x55u8; 32]).await.expect("store session");

        // 10 MiB body (representative large screenshot/file-transfer)
        let body_len = 10 * 1024 * 1024;
        let mut raw = vec![0xAAu8; body_len];
        raw[..CONNECTION_ID_LEN].copy_from_slice(&conn_id.0);

        let result = collect_body_with_magic_precheck(
            make_body(raw.clone()),
            MAX_AGENT_MESSAGE_LEN,
            Some(&ecdh_repo),
        )
        .await;
        assert_eq!(
            result.as_deref(),
            Some(raw.as_slice()),
            "10 MiB ECDH session body (screenshot) must pass precheck"
        );
    }

    /// Without an EcdhRepository, ECDH-shaped traffic >4 MiB is still rejected
    /// (preserves the DoS mitigation for callers that don't pass a DB).
    #[tokio::test]
    async fn large_ecdh_body_rejected_without_db() {
        let body_len = MAX_NONLEGACY_PREAUTH_BODY_LEN + 1024;
        let raw = vec![0xFFu8; body_len];

        let result =
            collect_body_with_magic_precheck(make_body(raw), MAX_AGENT_MESSAGE_LEN, None).await;
        assert!(result.is_none(), "body >4 MiB without ecdh_db must be rejected at pre-auth cap");
    }

    // ── 请求体读取期限（mrpyu）────────────────────────────────────────

    /// 整包期限随包体增大而增大，并始终落在 [2 分钟, 30 分钟]。
    #[test]
    fn body_read_timeout_clamps_to_floor_and_ceiling() {
        assert_eq!(body_read_timeout(1), BODY_TRANSFER_TIMEOUT_FLOOR);
        assert_eq!(body_read_timeout(8 * 1024 * 1024), Duration::from_secs(512));
        assert_eq!(body_read_timeout(usize::MAX), BODY_TRANSFER_TIMEOUT_CEILING);
    }

    /// 半开连接：发来半截请求体后永远不再来数据，读取必须在空闲超时后放弃，
    /// 而不是永久持有传输租约。用毫秒级参数避免测试真的等 30 秒。
    #[tokio::test]
    async fn stalled_body_read_aborts_after_idle_timeout() {
        use futures_util::StreamExt as _;

        let prefix = vec![0xAB_u8; NONLEGACY_PRECHECK_HEADER_LEN];
        let stream = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(prefix))])
            .chain(futures_util::stream::pending::<Result<Bytes, std::io::Error>>());
        let body = Body::from_stream(stream);

        let started = Instant::now();
        let collected = collect_body_with_limits(
            body,
            MAX_AGENT_MESSAGE_LEN,
            None,
            None,
            Duration::from_millis(20),
            Duration::from_millis(500),
        )
        .await;

        assert!(collected.is_none(), "stalled body must be dropped");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "idle timeout must fire promptly, elapsed {:?}",
            started.elapsed()
        );
    }
}
