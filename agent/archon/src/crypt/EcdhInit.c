/*
 * EcdhInit.c — Archon ECDH key exchange protocol implementation.
 *
 * Wire format matches common/src/crypto/ecdh.rs exactly so the existing
 * teamserver ECDH dispatch path handles Archon registration without changes.
 *
 * HKDF-SHA256 matches: Hkdf::<Sha256>::new(None, shared_secret).expand(info, &mut key)
 * with info = "red-cell-ecdh-session-key-v1".
 */

#include <crypt/EcdhInit.h>
#include <crypt/X25519.h>
#include <crypt/Sha256.h>
#include <crypt/AesGcm.h>

/* HKDF info string matching the Rust constant in common/src/crypto/ecdh.rs */
static const ei_u8 HKDF_INFO[] = "red-cell-ecdh-session-key-v1";
#define HKDF_INFO_LEN  28  /* strlen("red-cell-ecdh-session-key-v1") */

/* ── Session key derivation ──────────────────────────────────────────────── */

static void derive_session_key(
    const ei_u8 shared_secret[32],
    ei_u8       session_key[32]
) {
    /* HKDF-SHA256 with no salt and info = HKDF_INFO.
     * Matches Rust: Hkdf::<Sha256>::new(None, prk).expand(info, &mut okm).
     * "No salt" means the PRK equals HMAC-SHA256(0^32, ikm) = hmac(0..0, shared_secret).
     * We apply HKDF extract first (salt = 0^32), then expand. */
    ei_u8 prk[SHA256_DIGEST_LEN];
    ei_u8 zero_salt[SHA256_DIGEST_LEN];
    ei_size_t i;

    for (i = 0; i < SHA256_DIGEST_LEN; i++) zero_salt[i] = 0;

    /* Extract: PRK = HMAC-SHA256(salt=0^32, IKM=shared_secret) */
    hmac_sha256(zero_salt, SHA256_DIGEST_LEN,
                shared_secret, 32,
                prk);

    /* Expand: OKM = HKDF-expand(PRK, info, 32) */
    hkdf_sha256_expand(prk, SHA256_DIGEST_LEN,
                       HKDF_INFO, HKDF_INFO_LEN,
                       session_key, 32);
}

/* ── Public API ──────────────────────────────────────────────────────────── */

ei_bool ecdh_build_registration_packet(
    const ei_u8 *listener_pubkey,
    const ei_u8 *metadata,
    ei_size_t    metadata_len,
    ei_u8       *out_packet,
    ei_size_t   *out_packet_len,
    ei_u8        out_session_key[32],
    ei_bool    (*rng_fill)(ei_u8 *buf, ei_size_t len),
    ei_u64       unix_now
) {
    ei_u8 eph_secret[32];
    ei_u8 eph_public[32];
    ei_u8 shared[32];
    ei_u8 plaintext[8 + 4096];  /* timestamp + up to ~4K metadata */
    ei_size_t pt_len;
    ei_size_t i;

    if (metadata_len > 4088) return EI_FALSE;

    /* 1. Generate ephemeral X25519 keypair */
    if (!rng_fill(eph_secret, 32)) return EI_FALSE;

    x25519_public_key(eph_public, eph_secret);

    /* 2. ECDH: shared_secret = eph_secret × listener_pubkey */
    x25519_diffie_hellman(shared, eph_secret, listener_pubkey);

    /* 3. Derive session key via HKDF-SHA256 */
    derive_session_key(shared, out_session_key);

    /* Wipe the ephemeral secret and shared secret immediately */
    for (i = 0; i < 32; i++) { eph_secret[i] = 0; shared[i] = 0; }

    /* 4. Build plaintext: timestamp(8 BE) | metadata */
    plaintext[0] = (ei_u8)(unix_now >> 56);
    plaintext[1] = (ei_u8)(unix_now >> 48);
    plaintext[2] = (ei_u8)(unix_now >> 40);
    plaintext[3] = (ei_u8)(unix_now >> 32);
    plaintext[4] = (ei_u8)(unix_now >> 24);
    plaintext[5] = (ei_u8)(unix_now >> 16);
    plaintext[6] = (ei_u8)(unix_now >>  8);
    plaintext[7] = (ei_u8)(unix_now      );
    for (i = 0; i < metadata_len; i++) plaintext[8 + i] = metadata[i];
    pt_len = 8 + metadata_len;

    /* 5. Seal with AES-256-GCM: output = nonce(12) | ciphertext | tag(16) */
    gcm_u8 gcm_nonce[AESGCM_NONCE_LEN];
    if (!rng_fill(gcm_nonce, AESGCM_NONCE_LEN)) return EI_FALSE;

    /* out_packet = ephemeral_pubkey(32) | nonce(12) | ciphertext | tag(16) */
    for (i = 0; i < 32; i++) out_packet[i] = eph_public[i];

    if (!aes256gcm_encrypt(
            (const gcm_u8 *)out_session_key,
            gcm_nonce,
            (const gcm_u8 *)plaintext,
            (gcm_size_t)pt_len,
            (gcm_u8 *)(out_packet + 32 + AESGCM_NONCE_LEN)
        )) return EI_FALSE;

    /* Write nonce into packet at bytes [32..44) */
    for (i = 0; i < AESGCM_NONCE_LEN; i++) out_packet[32 + i] = gcm_nonce[i];

    *out_packet_len = 32 + AESGCM_NONCE_LEN + pt_len + AESGCM_TAG_LEN;
    return EI_TRUE;
}

ei_bool ecdh_parse_registration_response(
    const ei_u8 *session_key,
    const ei_u8 *response,
    ei_size_t    response_len,
    ei_u8        out_connection_id[16],
    ei_u32      *out_agent_id
) {
    ei_u8 plaintext[4];
    gcm_size_t pt_len;
    ei_size_t i;

    /* Response: connection_id(16) | nonce(12) | ciphertext | tag(16) */
    if (response_len < (ei_size_t)ECDH_REG_RESP_MIN) return EI_FALSE;

    for (i = 0; i < 16; i++) out_connection_id[i] = response[i];

    /* Decrypt the sealed portion: nonce(12) | ciphertext | tag(16).
     * 服务端在 common/src/crypto/ecdh/handshake.rs::build_registration_response
     * 中把 connection_id(16) 绑进 AES-GCM 的 AAD，这里必须传同一段 AAD，
     * 否则 tag 校验永远失败（表现为注册成功入库但 agent 永远不 checkin）。 */
    pt_len = aes256gcm_open_aad(
        (const gcm_u8 *)session_key,
        (const gcm_u8 *)response, 16,     /* AAD = connection_id */
        (const gcm_u8 *)(response + 16),  /* nonce starts at byte 16 */
        (gcm_size_t)(response_len - 16),
        (gcm_u8 *)plaintext
    );

    /* Plaintext must be exactly 4 bytes (agent_id, little-endian) */
    if (pt_len != 4) return EI_FALSE;

    *out_agent_id = (ei_u32)plaintext[0]
                 | ((ei_u32)plaintext[1] << 8)
                 | ((ei_u32)plaintext[2] << 16)
                 | ((ei_u32)plaintext[3] << 24);
    return EI_TRUE;
}

ei_bool ecdh_build_session_packet(
    const ei_u8 *session_key,
    ei_u32       agent_id,
    ei_u64       seq,
    const ei_u8 *payload,
    ei_size_t    payload_len,
    ei_u8       *out,
    ei_size_t   *out_len
) {
    gcm_u8 nonce[AESGCM_NONCE_LEN];
    ei_size_t i;

    /* Native Wire v3 header: ver | flags | cmd u16 | agent_id u32 | seq u64 (all LE). */
    out[0]  = (ei_u8)ECDH_NATIVE_VERSION;
    out[1]  = 0;
    out[2]  = 1;
    out[3]  = 0;
    out[4]  = (ei_u8)(agent_id      );
    out[5]  = (ei_u8)(agent_id >>  8);
    out[6]  = (ei_u8)(agent_id >> 16);
    out[7]  = (ei_u8)(agent_id >> 24);
    for (i = 0; i < 8; i++) out[8 + i] = (ei_u8)(seq >> (8 * i));

    /* nonce = direction(U32 LE=0) | seq(U64 LE) */
    for (i = 0; i < 4; i++) nonce[i] = 0;
    for (i = 0; i < 8; i++) nonce[4 + i] = (ei_u8)(seq >> (8 * i));

    if (!aes256gcm_encrypt_aad(
            (const gcm_u8 *)session_key,
            nonce,
            out, ECDH_NATIVE_HEADER_LEN,
            (const gcm_u8 *)payload, (gcm_size_t)payload_len,
            (gcm_u8 *)(out + ECDH_NATIVE_HEADER_LEN)
        )) return EI_FALSE;

    *out_len = (ei_size_t)(ECDH_NATIVE_HEADER_LEN + payload_len + ECDH_NATIVE_TAG_LEN);
    return EI_TRUE;
}

ei_bool ecdh_open_session_response(
    const ei_u8 *session_key,
    ei_u32       agent_id,
    ei_u64       seq,
    const ei_u8 *response,
    ei_size_t    response_len,
    ei_u8       *out,
    ei_size_t   *out_len
) {
    gcm_u8 nonce[AESGCM_NONCE_LEN];
    ei_size_t i;
    ei_u64   got_agent;
    ei_u64   got_seq;

    if (response_len < (ei_size_t)ECDH_SESS_RESP_MIN) return EI_FALSE;
    if (response[0] != (ei_u8)ECDH_NATIVE_VERSION) return EI_FALSE;
    if (response[1] != 0x01) return EI_FALSE; /* flags: server→agent */
    if (response[2] != 0x02 || response[3] != 0x00) return EI_FALSE; /* cmd=SessionResponse */

    got_agent = (ei_u64)response[4]
              | ((ei_u64)response[5] << 8)
              | ((ei_u64)response[6] << 16)
              | ((ei_u64)response[7] << 24);
    got_seq = 0;
    for (i = 0; i < 8; i++) got_seq |= (ei_u64)response[8 + i] << (8 * i);
    if (got_agent != (ei_u64)agent_id || got_seq != seq) return EI_FALSE;

    /* nonce = direction(U32 LE=1) | seq(U64 LE) */
    nonce[0] = 1; nonce[1] = 0; nonce[2] = 0; nonce[3] = 0;
    for (i = 0; i < 8; i++) nonce[4 + i] = (ei_u8)(seq >> (8 * i));

    if (!aes256gcm_decrypt_aad(
            (const gcm_u8 *)session_key,
            nonce,
            response, ECDH_NATIVE_HEADER_LEN,
            (const gcm_u8 *)(response + ECDH_NATIVE_HEADER_LEN),
            (gcm_size_t)(response_len - ECDH_NATIVE_HEADER_LEN),
            (gcm_u8 *)out
        )) return EI_FALSE;

    *out_len = (ei_size_t)(response_len - ECDH_NATIVE_HEADER_LEN - ECDH_NATIVE_TAG_LEN);
    return EI_TRUE;
}
