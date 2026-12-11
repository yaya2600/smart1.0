//! Agent 协议回归测具。
//!
//! 只保留仍在使用的 Demon 报文构造器：这些函数拼出的字节流就是
//! `DemonPacketParser` 真正要吃的线上格式，测试用它们把 agent 侧行为
//! 固定下来。原先 teamserver 测试里的 HTTP / WebSocket 测具随
//! teamserver crate 一并退役，不再保留。
// 并非每个测试文件都会用到全部构造器，这里统一放行 dead_code。
#![allow(dead_code)]

use red_cell_common::crypto::{
    AGENT_IV_LENGTH, AGENT_KEY_LENGTH, encrypt_agent_data, encrypt_agent_data_at_offset,
};
use red_cell_common::demon::{DemonCommand, DemonEnvelope};

/// 构造一个合法的 Demon `DemonInit` 信封。
///
/// 元数据字段使用固定测试值（主机名 `wkstn-01` 等），下游断言直接对它们取值。
pub fn valid_demon_init_body(
    agent_id: u32,
    key: [u8; AGENT_KEY_LENGTH],
    iv: [u8; AGENT_IV_LENGTH],
) -> Vec<u8> {
    let mut metadata = Vec::new();
    metadata.extend_from_slice(&agent_id.to_be_bytes());
    add_length_prefixed_bytes_be(&mut metadata, b"wkstn-01");
    add_length_prefixed_bytes_be(&mut metadata, b"operator");
    add_length_prefixed_bytes_be(&mut metadata, b"REDCELL");
    add_length_prefixed_bytes_be(&mut metadata, b"10.0.0.25");
    add_length_prefixed_utf16_le(&mut metadata, "C:\\Windows\\explorer.exe");
    metadata.extend_from_slice(&1337_u32.to_be_bytes());
    metadata.extend_from_slice(&1338_u32.to_be_bytes());
    metadata.extend_from_slice(&512_u32.to_be_bytes());
    metadata.extend_from_slice(&2_u32.to_be_bytes());
    metadata.extend_from_slice(&1_u32.to_be_bytes());
    metadata.extend_from_slice(&0x401000_u64.to_be_bytes());
    metadata.extend_from_slice(&10_u32.to_be_bytes());
    metadata.extend_from_slice(&0_u32.to_be_bytes());
    metadata.extend_from_slice(&1_u32.to_be_bytes());
    metadata.extend_from_slice(&0_u32.to_be_bytes());
    metadata.extend_from_slice(&22000_u32.to_be_bytes());
    metadata.extend_from_slice(&9_u32.to_be_bytes());
    metadata.extend_from_slice(&15_u32.to_be_bytes());
    metadata.extend_from_slice(&20_u32.to_be_bytes());
    metadata.extend_from_slice(&1_893_456_000_u64.to_be_bytes());
    metadata.extend_from_slice(&0b101010_u32.to_be_bytes());

    let encrypted =
        encrypt_agent_data(&key, &iv, &metadata).expect("metadata encryption should succeed");
    let payload = [
        u32::from(DemonCommand::DemonInit).to_be_bytes().as_slice(),
        7_u32.to_be_bytes().as_slice(),
        key.as_slice(),
        iv.as_slice(),
        encrypted.as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, payload)
        .unwrap_or_else(|error| panic!("failed to build demon init request body: {error}"))
        .to_bytes()
}

/// 在标准元数据之后追加扩展标志字，构造带扩展位的 `DemonInit` 信封。
///
/// 目前用于注册声明单调 CTR 模式（`INIT_EXT_MONOTONIC_CTR`）的 agent；
/// 其余字段与 [`valid_demon_init_body`] 完全一致。
pub fn valid_demon_init_body_with_ext_flags(
    agent_id: u32,
    key: [u8; AGENT_KEY_LENGTH],
    iv: [u8; AGENT_IV_LENGTH],
    ext_flags: u32,
) -> Vec<u8> {
    let mut metadata = Vec::new();
    metadata.extend_from_slice(&agent_id.to_be_bytes());
    add_length_prefixed_bytes_be(&mut metadata, b"wkstn-01");
    add_length_prefixed_bytes_be(&mut metadata, b"operator");
    add_length_prefixed_bytes_be(&mut metadata, b"REDCELL");
    add_length_prefixed_bytes_be(&mut metadata, b"10.0.0.25");
    add_length_prefixed_utf16_le(&mut metadata, "C:\\Windows\\explorer.exe");
    metadata.extend_from_slice(&1337_u32.to_be_bytes());
    metadata.extend_from_slice(&1338_u32.to_be_bytes());
    metadata.extend_from_slice(&512_u32.to_be_bytes());
    metadata.extend_from_slice(&2_u32.to_be_bytes());
    metadata.extend_from_slice(&1_u32.to_be_bytes());
    metadata.extend_from_slice(&0x401000_u64.to_be_bytes());
    metadata.extend_from_slice(&10_u32.to_be_bytes());
    metadata.extend_from_slice(&0_u32.to_be_bytes());
    metadata.extend_from_slice(&1_u32.to_be_bytes());
    metadata.extend_from_slice(&0_u32.to_be_bytes());
    metadata.extend_from_slice(&22000_u32.to_be_bytes());
    metadata.extend_from_slice(&9_u32.to_be_bytes());
    metadata.extend_from_slice(&15_u32.to_be_bytes());
    metadata.extend_from_slice(&20_u32.to_be_bytes());
    metadata.extend_from_slice(&1_893_456_000_u64.to_be_bytes());
    metadata.extend_from_slice(&0b101010_u32.to_be_bytes());
    // Specter / 单调 CTR 扩展：在工作时段字段之后追加扩展标志。
    metadata.extend_from_slice(&ext_flags.to_be_bytes());

    let encrypted =
        encrypt_agent_data(&key, &iv, &metadata).expect("metadata encryption should succeed");
    let payload = [
        u32::from(DemonCommand::DemonInit).to_be_bytes().as_slice(),
        7_u32.to_be_bytes().as_slice(),
        key.as_slice(),
        iv.as_slice(),
        encrypted.as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, payload)
        .unwrap_or_else(|error| panic!("failed to build demon init request body: {error}"))
        .to_bytes()
}

/// 构造注册之后的一次 Demon 回调信封。
///
/// `ctr_offset` 必须是调用时刻累计的 AES-CTR 块偏移，服务端据此解密。
pub fn valid_demon_callback_body(
    agent_id: u32,
    key: [u8; AGENT_KEY_LENGTH],
    iv: [u8; AGENT_IV_LENGTH],
    ctr_offset: u64,
    command_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Vec<u8> {
    let is_get_job = command_id == u32::from(DemonCommand::CommandGetJob);
    let decrypted = if is_get_job {
        // Demon 批量格式：GET_JOB 是容器，加密体里装着零个或多个
        // [cmd(4)|req(4)|len(4)|data] 子包。空载荷即心跳（没有待取输出）。
        Vec::new()
    } else {
        let mut buf = Vec::new();
        buf.extend_from_slice(
            &u32::try_from(payload.len()).expect("test data fits in u32").to_be_bytes(),
        );
        buf.extend_from_slice(payload);
        buf
    };

    let encrypted = encrypt_agent_data_at_offset(&key, &iv, ctr_offset, &decrypted)
        .unwrap_or_else(|error| panic!("callback encrypt failed: {error}"));
    let body = [
        command_id.to_be_bytes().as_slice(),
        request_id.to_be_bytes().as_slice(),
        encrypted.as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, body)
        .unwrap_or_else(|error| panic!("failed to build demon callback request body: {error}"))
        .to_bytes()
}

/// 构造一次 Demon 重连探测信封。
///
/// 重连探测就是载荷为空的 `DEMON_INIT` 包：不带加密元数据。服务端把空体
/// 识别为重连信号，返回重连确认，而不是当成一次全新注册。
pub fn valid_demon_reconnect_body(agent_id: u32) -> Vec<u8> {
    let payload = [
        u32::from(DemonCommand::DemonInit).to_be_bytes().as_slice(),
        7_u32.to_be_bytes().as_slice(),
    ]
    .concat();

    DemonEnvelope::new(agent_id, payload)
        .unwrap_or_else(|error| panic!("failed to build demon reconnect request body: {error}"))
        .to_bytes()
}

/// 序列化一个 `CommandOutput` 载荷（小端长度前缀 + UTF-8 正文）。
pub fn command_output_payload(output: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(
        &u32::try_from(output.len()).expect("test data fits in u32").to_le_bytes(),
    );
    payload.extend_from_slice(output.as_bytes());
    payload
}

/// 把 `value` 以大端长度前缀追加到缓冲区。
pub fn add_length_prefixed_bytes_be(buffer: &mut Vec<u8>, value: &[u8]) {
    buffer.extend_from_slice(
        &u32::try_from(value.len()).expect("test data fits in u32").to_be_bytes(),
    );
    buffer.extend_from_slice(value);
}

/// 把 `value` 按大端长度前缀 + UTF-16LE（含结尾空字符）追加到缓冲区。
///
/// Demon agent 用 UTF-16 小端表示字符串（对齐 Windows 原生 `WCHAR`/`wchar_t`）；
/// 长度前缀本身采用大端，与 Demon 二进制协议其余部分保持一致。
pub fn add_length_prefixed_utf16_le(buffer: &mut Vec<u8>, value: &str) {
    let mut encoded: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
    encoded.extend_from_slice(&[0, 0]);
    add_length_prefixed_bytes_be(buffer, &encoded);
}
