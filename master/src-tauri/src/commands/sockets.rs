//! SOCKS5 中继与反向端口转发（rportfwd）命令。
//!
//! 对应测试计划 4.28 / 4.29。两类操作走的是两条完全不同的链路：
//!
//! - **SOCKS5**：监听器由本进程自己起（`SocketRelayManager` 默认绑定
//!   `127.0.0.1:<port>`，可由调用方指定网卡，如 `0.0.0.0`），`core` 在入队前就把 `socks add/list/kill/clear`
//!   拦下来直接处理（见 `agent_tasks::agents::handle_teamserver_socket_task`），
//!   所以这里**直调 `state.sockets`**，不能走 `agent.task`，否则任务会在
//!   agent 侧被当成不支持的命令。
//! - **rportfwd**：真正的转发逻辑在 agent 上执行，本进程只记一份展示账本。
//!   因此 `add/remove/clear` 必须打包成 CommandID=2540 的 `agent.task` 入队，
//!   列表则读 `SocketRelayManager` 里由 agent 回包填好的记录。
//!
//! 参数校验只覆盖「明显非法、agent 侧必然解析失败」的输入（IPv4 形态、
//! 端口范围）；真正的协议解析仍以 `core` 的 `encode_socket_payload` 为准。

use std::sync::Arc;

use serde_json::{Value, json};
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::CoreCommand;
use tauri::State;

use super::dispatcher;
use super::screen::parse_agent_id;
use super::to_command_error;

/// Demon `CommandSocket` 的命令号；SOCKS 四类与 rportfwd 四类共用。
const SOCKET_COMMAND_ID: u32 = 2540;

/// 入队时使用的会话命令名，与前端 `agentTask` 走同一条通道。
const AGENT_TASK_COMMAND: &str = "agent.task";

/// SOCKS5 监听器的默认绑定地址：仅回环。
///
/// SOCKS5 中继不带认证，默认只允许本机使用；需要经跳板对外开放时，操作者必须
/// 显式选择地址并自行评估暴露面。
const DEFAULT_SOCKS_BIND: &str = "127.0.0.1";

/// 端口下界。0 只在 core 内部用于「让内核挑端口」的测试路径，UI 传 0 无意义。
const PORT_MIN: u16 = 1;

/// 端口上界，即 `u16::MAX`。
const PORT_MAX: u16 = u16::MAX;

/// IPv4 点分十进制固定 4 段。
const IPV4_SEGMENTS: usize = 4;

/// 单个 IPv4 段的字符数上限（`255` 为 3 位）。
const IPV4_SEGMENT_MAX_CHARS: usize = 3;

/// 列出该 agent 当前所有 SOCKS5 监听器。
///
/// 返回 `[{ port, localAddr }]`；未知 agent 返回空数组而不是错误，
/// 前端可以无差别渲染。
#[tauri::command]
pub async fn socks_list(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let servers = state.sockets.agent_socks_servers(id).await;
    let rows: Vec<Value> = servers
        .into_iter()
        .map(|server| json!({ "port": server.port, "localAddr": server.local_addr }))
        .collect();
    Ok(Value::Array(rows))
}

/// 在 master 本机指定地址上启动一个 SOCKS5 监听器。
///
/// `bind_addr` 缺省或为空白时绑定 `127.0.0.1`；传入 `0.0.0.0` 等非回环地址会
/// 把无认证的 SOCKS5 暴露到对应网卡，调用方需自行确认暴露面。地址必须是合法
/// IPv4 点分十进制，端口必须是 1..=65535。
#[tauri::command]
pub async fn socks_add(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    port: String,
    bind_addr: Option<String>,
) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let parsed = parse_port(&port)?;
    let bind = resolve_socks_bind(bind_addr)?;
    let message = state
        .sockets
        .add_socks_server_on(id, Some(&bind), &parsed.to_string())
        .await
        .map_err(|error| error.to_string())?;
    tracing::info!(
        agent_id = format_args!("{id:08X}"),
        port = parsed,
        bind_addr = %bind,
        "SOCKS5 监听器已启动"
    );
    Ok(json!({ "message": message, "port": parsed, "bindAddr": bind }))
}

/// 关闭该 agent 的单个 SOCKS5 监听器。
#[tauri::command]
pub async fn socks_kill(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    port: String,
) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let parsed = parse_port(&port)?;
    let message = state
        .sockets
        .remove_socks_server(id, &parsed.to_string())
        .await
        .map_err(|error| error.to_string())?;
    tracing::info!(agent_id = format_args!("{id:08X}"), port = parsed, "SOCKS5 监听器已关闭");
    Ok(json!({ "message": message }))
}

/// 关闭该 agent 的全部 SOCKS5 监听器。
#[tauri::command]
pub async fn socks_clear(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let message = state.sockets.clear_socks_servers(id).await.map_err(|error| error.to_string())?;
    tracing::info!(agent_id = format_args!("{id:08X}"), "SOCKS5 监听器已全部关闭");
    Ok(json!({ "message": message }))
}

/// 列出该 agent 当前所有反向端口转发。
///
/// 返回 `[{ socketId, display }]`。`socketId` 是移除单条时回传给 agent 的键。
#[tauri::command]
pub async fn rportfwd_list(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let entries = state.sockets.agent_port_fwds(id).await;
    let rows: Vec<Value> = entries
        .into_iter()
        .map(|entry| json!({ "socketId": entry.socket_id, "display": entry.display }))
        .collect();
    Ok(Value::Array(rows))
}

/// 下发 `rportfwd add`：`Params` 固定 `绑定IP;绑定端口;目标IP;目标端口` 四段。
#[tauri::command]
pub async fn rportfwd_add(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    bind_ip: String,
    bind_port: String,
    forward_ip: String,
    forward_port: String,
) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let bind_ip = parse_ipv4(&bind_ip)?;
    let forward_ip = parse_ipv4(&forward_ip)?;
    let bind_port = parse_port(&bind_port)?;
    let forward_port = parse_port(&forward_port)?;
    let params = format!("{bind_ip};{bind_port};{forward_ip};{forward_port}");
    enqueue_socket_task(state.inner(), id, "rportfwd add", Some(&params)).await
}

/// 下发 `rportfwd remove`：`Params` 是 socket ID 的十六进制文本（不带 `0x`）。
#[tauri::command]
pub async fn rportfwd_remove(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    socket_id: u32,
) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    let params = format!("{socket_id:x}");
    enqueue_socket_task(state.inner(), id, "rportfwd remove", Some(&params)).await
}

/// 下发 `rportfwd clear`：无载荷，agent 清空自己全部转发。
#[tauri::command]
pub async fn rportfwd_clear(
    state: State<'_, Arc<Core>>,
    agent_id: String,
) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    enqueue_socket_task(state.inner(), id, "rportfwd clear", None).await
}

/// 把一条 socket 子命令打包成 `agent.task` 并入队。
///
/// `CommandID` 用字符串 `"2540"`：`parse_task_info` 两种形态都收，这里与
/// 其他前端调用点保持一致，避免数字/字符串混用带来的排查噪音。
async fn enqueue_socket_task(
    core: &Arc<Core>,
    agent_id: u32,
    subcommand: &str,
    params: Option<&str>,
) -> Result<Value, String> {
    let mut body = json!({
        "DemonID": format!("{agent_id:08X}"),
        "CommandID": SOCKET_COMMAND_ID.to_string(),
        "Command": subcommand,
        // 空 TaskID 由服务端补号。
        "TaskID": "",
    });
    // 只往既有的对象里插字段：`json!` 已保证 body 是对象，
    // 这样写可避免 `IndexMut` 在非对象时的 panic 语义。
    if let (Some(params), Value::Object(map)) = (params, &mut body) {
        map.insert(String::from("Params"), Value::String(params.to_owned()));
    }
    let queue_command =
        CoreCommand::SessionCommand { command: AGENT_TASK_COMMAND.to_owned(), params: body };
    let result = dispatcher(core).dispatch(queue_command).await.map_err(to_command_error)?;
    tracing::info!(
        agent_id = format_args!("{agent_id:08X}"),
        subcommand = %subcommand,
        "socket 子命令已入队",
    );
    Ok(result)
}

/// 归一 SOCKS5 监听地址：缺省或空白落到默认回环，其余按 IPv4 校验。
fn resolve_socks_bind(bind_addr: Option<String>) -> Result<String, String> {
    match bind_addr {
        Some(value) if !value.trim().is_empty() => parse_ipv4(&value),
        _ => Ok(DEFAULT_SOCKS_BIND.to_string()),
    }
}

/// 校验并规范化 IPv4 点分十进制地址。
///
/// 逐段用 `u8` 解析：负数、超过 255、空段都会失败；返回原文本（去首尾空白），
/// 保持 `Params` 里看到的值与用户输入一致。
fn parse_ipv4(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("IP 地址不能为空".to_string());
    }
    let segments: Vec<&str> = trimmed.split('.').collect();
    if segments.len() != IPV4_SEGMENTS {
        return Err(format!("IP 地址必须是点分四段：{input}"));
    }
    for segment in &segments {
        if segment.is_empty() || segment.len() > IPV4_SEGMENT_MAX_CHARS {
            return Err(format!("IP 地址段长度不合法：{input}"));
        }
        segment.parse::<u8>().map_err(|_| format!("IP 地址段必须是 0..=255 的整数：{input}"))?;
    }
    Ok(trimmed.to_string())
}

/// 校验端口：1..=65535 的十进制整数。
fn parse_port(input: &str) -> Result<u16, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("端口不能为空".to_string());
    }
    let port: u16 = trimmed.parse().map_err(|_| format!("端口必须是十进制整数：{input}"))?;
    if !(PORT_MIN..=PORT_MAX).contains(&port) {
        return Err(format!("端口必须在 {PORT_MIN}..={PORT_MAX} 之间：{input}"));
    }
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 监听地址缺省/空白回落到 127.0.0.1，显式地址原样保留。
    #[test]
    fn socks_bind_defaults_to_loopback() {
        assert_eq!(resolve_socks_bind(None).expect("缺省应回落默认地址"), "127.0.0.1");
        assert_eq!(
            resolve_socks_bind(Some("   ".to_string())).expect("空白应回落默认地址"),
            "127.0.0.1"
        );
        assert_eq!(
            resolve_socks_bind(Some(" 0.0.0.0 ".to_string())).expect("显式地址应被接受"),
            "0.0.0.0"
        );
        assert!(resolve_socks_bind(Some("10.10.10".to_string())).is_err());
    }

    /// 合法 IPv4 原样返回（允许首尾空白）。
    #[test]
    fn ipv4_accepts_valid_addresses() {
        assert_eq!(parse_ipv4("0.0.0.0").expect("合法 IPv4 应被接受"), "0.0.0.0");
        assert_eq!(parse_ipv4(" 10.10.10.61 ").expect("带空白的合法 IPv4 应被接受"), "10.10.10.61");
        assert_eq!(parse_ipv4("255.255.255.255").expect("上界 IPv4 应被接受"), "255.255.255.255");
    }

    /// 段数不对、空段、越界、非数字都必须拒绝。
    #[test]
    fn ipv4_rejects_invalid_addresses() {
        assert!(parse_ipv4("").is_err());
        assert!(parse_ipv4("10.10.10").is_err());
        assert!(parse_ipv4("10.10.10.61.1").is_err());
        assert!(parse_ipv4("10..10.61").is_err());
        assert!(parse_ipv4("10.10.10.256").is_err());
        assert!(parse_ipv4("10.10.10.abc").is_err());
        assert!(parse_ipv4("10.10.10.-1").is_err());
    }

    /// 端口边界：1 与 65535 通过，0 与 65536 拒绝。
    #[test]
    fn port_enforces_range() {
        assert_eq!(parse_port("1").expect("端口下界 1 应被接受"), 1);
        assert_eq!(parse_port(" 65535 ").expect("端口上界 65535 应被接受"), 65535);
        assert!(parse_port("0").is_err());
        assert!(parse_port("65536").is_err());
        assert!(parse_port("-1").is_err());
        assert!(parse_port("").is_err());
        assert!(parse_port("abc").is_err());
    }
}
