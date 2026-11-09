//! `agent screen` —— 启动 / 停止 Demon 实时屏幕流（Demon 命令号 2590）。
//!
//! 载荷布局由协议定稿（不得更改）：
//!
//! | 偏移 | 长度 | 含义 |
//! | --- | --- | --- |
//! | 0 | 1 | action：1=启动，0=停止 |
//! | 1 | 2 | UDP 端口，u16 大端（仅在总长 >= 3 时存在） |
//! | 3 | 1 | host 的 UTF-8 字节长度（仅在总长 >= 4 时存在） |
//! | 4 | N | host 的 UTF-8 字节，N <= 255 |
//!
//! 注意：host 的长度字段排在 u16 端口之后，所以 `--host` 必须同时给出
//! `--port`，否则字节偏移会对不上。

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use tracing::instrument;

use red_cell_common::demon::COMMAND_SCREEN_STREAM_ID;

use super::types::{ScreenAction, ScreenStreamResult};
use super::wire::TaskQueuedResponse;
use crate::AgentId;
use crate::client::ApiClient;
use crate::error::CliError;

/// 2590 载荷 byte0 的取值：停止动作（协议定稿：0=停止）。
const SCREEN_ACTION_STOP: u8 = 0;
/// 2590 载荷 byte0 的取值：启动动作（协议定稿：1=启动）。
const SCREEN_ACTION_START: u8 = 1;
/// host 字段 UTF-8 编码后的最大字节数；byte3 用一个 u8 存长度。
const SCREEN_HOST_MAX_BYTES: usize = 255;
/// UDP 端口下界：端口 0 不是合法目标端口（协议定稿 port 1..=65535）。
const SCREEN_PORT_MIN: u32 = 1;
/// UDP 端口上界：u16 无符号最大值（协议定稿 port 1..=65535）。
const SCREEN_PORT_MAX: u32 = 65_535;
/// 把 u16 拆成大端两字节时，高字节需要的右移位数（1 字节 = 8 位）。
const UINT16_HIGH_SHIFT_BITS: u32 = 8;
/// 取 u16 低字节的掩码（0xFF 即低 8 位全 1）。
const UINT16_LOW_BYTE_MASK: u16 = 0xFF;

/// 启动任务写入 CommandLine 的展示文本；agent 不解析该字段，仅供审计与日志。
const COMMAND_LINE_START: &str = "screen-stream start";
/// 停止任务写入 CommandLine 的展示文本。
const COMMAND_LINE_STOP: &str = "screen-stream stop";

/// 按已定稿的 2590 载荷布局构造字节串。
///
/// - `start = false`：返回 `[0]`，忽略 host / port（停止动作只有 1 字节）。
/// - `start = true` 且没有端口：返回 `[1]`；此时若给了 host 则报错，
///   因为载荷要求 host 之前必须先有 u16 端口。
/// - 有端口：返回 `[1, port_hi, port_lo]`，再按需追加 `host_len` + host UTF-8。
///
/// # Errors
///
/// 返回 [CliError::InvalidArgs] 的情况：host 缺少 port、port 越界、
/// host 的 UTF-8 编码超过 255 字节。
// CliError 是 crate 级错误类型，最大变体超过 clippy 阈值；这是既有架构现状，
// 本函数沿用同一错误类型，不额外引入 Box 包装。
#[allow(clippy::result_large_err)]
pub(crate) fn build_screen_stream_payload(
    start: bool,
    host: Option<&str>,
    port: Option<u32>,
) -> Result<Vec<u8>, CliError> {
    // 停止动作固定 1 字节，后面的可选字段全部不参与编码。
    if !start {
        return Ok(vec![SCREEN_ACTION_STOP]);
    }

    let Some(port) = port else {
        if host.is_some() {
            return Err(CliError::InvalidArgs(
                "--host requires --port (2590 payload places host after the u16 port)".to_owned(),
            ));
        }
        return Ok(vec![SCREEN_ACTION_START]);
    };

    if !(SCREEN_PORT_MIN..=SCREEN_PORT_MAX).contains(&port) {
        return Err(CliError::InvalidArgs(format!(
            "port must be in {SCREEN_PORT_MIN}..={SCREEN_PORT_MAX}, got {port}"
        )));
    }

    // 上面的范围检查保证值落在 u16 内，这里的转换不会截断。
    let port_u16 = u16::try_from(port).map_err(|_| {
        CliError::InvalidArgs(format!(
            "port must be in {SCREEN_PORT_MIN}..={SCREEN_PORT_MAX}, got {port}"
        ))
    })?;

    let mut payload = vec![
        SCREEN_ACTION_START,
        (port_u16 >> UINT16_HIGH_SHIFT_BITS) as u8,
        (port_u16 & UINT16_LOW_BYTE_MASK) as u8,
    ];

    if let Some(host) = host {
        let host_bytes = host.as_bytes();
        if host_bytes.len() > SCREEN_HOST_MAX_BYTES {
            return Err(CliError::InvalidArgs(format!(
                "host is {} bytes; maximum is {SCREEN_HOST_MAX_BYTES}",
                host_bytes.len()
            )));
        }
        // 长度已校验 <= 255，转 u8 不会截断。
        payload.push(host_bytes.len() as u8);
        payload.extend_from_slice(host_bytes);
    }

    Ok(payload)
}

/// 提交屏幕流启停任务到 `POST /agents/{id}/task`。
///
/// 请求体把构造好的 2590 字节串 base64 编码后放进 PayloadBase64；
/// teamserver 的 raw_task_payload 会优先取该字段作为原始载荷，
/// 因此不需要经过任何 per-command 编码器。
///
/// # Errors
///
/// 载荷构造失败时返回 [CliError::InvalidArgs]；HTTP 失败时透传
/// [ApiClient] 的错误映射（退出码见根 AGENTS.md）。
// 同上：沿用 crate 级 CliError，不改变既有错误类型约定。
#[allow(clippy::result_large_err)]
#[instrument(skip(client))]
pub(crate) async fn submit_screen_stream(
    client: &ApiClient,
    id: AgentId,
    start: bool,
    host: Option<&str>,
    port: Option<u32>,
) -> Result<ScreenStreamResult, CliError> {
    let payload = build_screen_stream_payload(start, host, port)?;
    let payload_base64 = BASE64.encode(&payload);

    #[derive(Serialize)]
    struct Body<'a> {
        /// 展示用命令行；agent 不解析。
        #[serde(rename = "CommandLine")]
        command_line: &'a str,
        /// Demon 命令号（2590 的十进制字符串）。
        #[serde(rename = "CommandID")]
        command_id: &'a str,
        /// 目标 agent 的十六进制 ID。
        #[serde(rename = "DemonID")]
        demon_id: &'a str,
        /// 留空由 teamserver 的 next_task_id() 分配。
        #[serde(rename = "TaskID")]
        task_id: &'static str,
        /// 原始 2590 载荷的 base64 编码。
        #[serde(rename = "PayloadBase64")]
        payload_base64: &'a str,
    }

    let demon_id = id.to_string();
    let command_line = if start { COMMAND_LINE_START } else { COMMAND_LINE_STOP };

    let resp: TaskQueuedResponse = client
        .post(
            &format!("/agents/{id}/task"),
            &Body {
                command_line,
                command_id: COMMAND_SCREEN_STREAM_ID,
                demon_id: &demon_id,
                task_id: "",
                payload_base64: &payload_base64,
            },
        )
        .await?;

    Ok(ScreenStreamResult {
        agent_id: id,
        action: if start { ScreenAction::Start } else { ScreenAction::Stop },
        host: host.map(str::to_owned),
        // 构造阶段已校验端口范围，这里的转换只会得到合法 u16。
        port: port.and_then(|value| u16::try_from(value).ok()),
        job_id: resp.task_id,
        payload_base64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 断言构造失败且错误类型为 InvalidArgs，返回错误文本便于断言。
    fn err_message(result: Result<Vec<u8>, CliError>) -> String {
        match result {
            Ok(payload) => panic!("expected error, got payload {payload:?}"),
            Err(CliError::InvalidArgs(message)) => message,
            Err(other) => panic!("expected InvalidArgs, got {other:?}"),
        }
    }

    /// 停止动作：载荷必须严格只有 1 个字节 `0`。
    #[test]
    fn stop_payload_is_single_zero_byte() {
        let payload = build_screen_stream_payload(false, None, None).expect("stop payload");
        assert_eq!(payload, vec![SCREEN_ACTION_STOP]);
        assert_eq!(payload.len(), 1);
    }

    /// 停止动作：即使传了 host / port 也必须忽略，只发 1 字节。
    #[test]
    fn stop_ignores_host_and_port() {
        let payload =
            build_screen_stream_payload(false, Some("127.0.0.1"), Some(2601)).expect("stop");
        assert_eq!(payload, vec![SCREEN_ACTION_STOP]);
    }

    /// 启动动作、无端口：只有 action 字节。
    #[test]
    fn start_without_port_is_single_one_byte() {
        let payload = build_screen_stream_payload(true, None, None).expect("start payload");
        assert_eq!(payload, vec![SCREEN_ACTION_START]);
    }

    /// 启动动作、带端口：u16 大端编码（2601 = 0x0A29）。
    #[test]
    fn start_with_port_encodes_big_endian() {
        let payload = build_screen_stream_payload(true, None, Some(2601)).expect("start+port");
        assert_eq!(payload, vec![SCREEN_ACTION_START, 0x0A, 0x29]);
    }

    /// 启动动作、带 host + 端口：追加 host_len 前缀和 host 的 UTF-8 字节。
    #[test]
    fn start_with_host_and_port_appends_length_prefixed_host() {
        let payload = build_screen_stream_payload(true, Some("127.0.0.1"), Some(2601))
            .expect("start+host+port");
        let mut expected = vec![SCREEN_ACTION_START, 0x0A, 0x29, 9];
        expected.extend_from_slice(b"127.0.0.1");
        assert_eq!(payload, expected);
    }

    /// host 缺少 port：报参数错误（载荷布局不允许 host 直接跟在 action 后）。
    #[test]
    fn host_without_port_is_rejected() {
        let message = err_message(build_screen_stream_payload(true, Some("127.0.0.1"), None));
        assert!(message.contains("--host requires --port"), "unexpected message: {message}");
    }

    /// host 超过 255 字节：报参数错误。
    #[test]
    fn host_longer_than_255_bytes_is_rejected() {
        let host = "a".repeat(SCREEN_HOST_MAX_BYTES + 1);
        let message = err_message(build_screen_stream_payload(true, Some(&host), Some(2601)));
        assert!(message.contains("maximum is 255"), "unexpected message: {message}");
    }

    /// 端口 0：报参数错误（合法范围 1..=65535）。
    #[test]
    fn port_zero_is_rejected() {
        let message = err_message(build_screen_stream_payload(true, None, Some(0)));
        assert!(message.contains("port must be in 1..=65535"), "unexpected message: {message}");
    }

    /// 端口 65536：超出 u16 上界，报参数错误。
    #[test]
    fn port_above_u16_max_is_rejected() {
        let message = err_message(build_screen_stream_payload(true, None, Some(65_536)));
        assert!(message.contains("port must be in 1..=65535"), "unexpected message: {message}");
    }

    /// host 恰好 255 字节：属于合法边界，应被接受。
    #[test]
    fn host_at_255_bytes_is_accepted() {
        let host = "a".repeat(SCREEN_HOST_MAX_BYTES);
        let payload = build_screen_stream_payload(true, Some(&host), Some(2601))
            .expect("255-byte host is legal");
        assert_eq!(payload[3], SCREEN_HOST_MAX_BYTES as u8);
        assert_eq!(payload.len(), 4 + SCREEN_HOST_MAX_BYTES);
    }
}
