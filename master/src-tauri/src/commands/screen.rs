//! 屏幕帧拉取命令（P4）：前端按节拍从进程内快照槽取「最新一帧」，不再走 WebSocket。
//!
//! 为什么是拉取而不是推送：单机单用户下没有第二个订阅者，画面只在有人看的时候
//! 才有意义。拉取模型下消费端慢只会看到旧帧，不会积压延迟；没人拉时整条链路
//! 完全静默，也不产生任何事件广播。
//!
//! 数据格式与旧 teamserver 端点保持一致：`[1 字节 flags][H.264 Annex-B 负载]`，
//! flags 的 bit0 是关键帧标志。这里只做**零改写的字节搬运**，不解析负载，
//! 因此后续换编码格式也不需要改本文件。
//!
//! 无帧时旧端点返回 204，这里统一映射成**空字节数组**：Tauri 的 `Response`
//! 不实现 `Serialize`，`Option<Response>` 拿不到命令返回值所需的实现，
//! 空数组是唯一能同时表达「成功」与「没有数据」的返回形态，
//! 前端按 `byteLength === 0` 判空。

use std::sync::Arc;

use serde_json::{Value, json};
use smartlink_app::Core;
use tauri::State;
use tauri::ipc::Response;

/// agent id 允许的最大十六进制位数（不含 `0x` 前缀）。
///
/// 真实 id 是 32 位十六进制；上限放到 64 位，一是给将来更宽的 id 留余量，
/// 二是挡住超长字符串把命令参数撑大。位数上限不能替代解析校验：
/// 超过 8 位的十六进制数会溢出 `u32`，必须在解析处单独报错。
pub(super) const AGENT_ID_MAX_DIGITS: usize = 64;

/// 从进程内快照槽拉取指定 agent 的最新完整帧。
///
/// 返回空 `Vec<u8>` 表示「当前还没有完整帧」（对应旧 teamserver 的 204）。
///
/// 本命令是同步的：读的是内存里的 `Mutex<HashMap>`，没有网络与磁盘等待，
/// 做成 async 只会白占一个异步任务槽。
#[tauri::command]
pub fn screen_frame(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Response, String> {
    let id = parse_agent_id(&agent_id)?;
    let Some(frame) = state.screen.latest(id) else {
        // 编码器尚未产出第一帧属于常态，不是错误。
        return Ok(Response::new(Vec::new()));
    };
    Ok(Response::new(encode_wire_frame(frame.flags.bits(), &frame.payload)))
}

/// 请求该 agent 立刻产出一个关键帧（IDR）。
///
/// 请求只登记到 `FrameSink` 的待处理表，由屏幕 UDP 循环下一拍取走并让 agent
/// 重置编码器；本命令不做网络等待，因此永远立即返回。
///
/// 前端在参考链断开（`screenRenderGate` 进入 frozen）时调用它，
/// 之后等待推送通道送达新关键帧即可恢复画面。
#[tauri::command]
pub fn screen_keyframe(state: State<'_, Arc<Core>>, agent_id: String) -> Result<Value, String> {
    let id = parse_agent_id(&agent_id)?;
    state.screen.request_keyframe(id);
    // `requested: true` 只表示「请求已登记」，不表示 agent 已经出帧。
    Ok(json!({ "requested": true }))
}

/// 订阅指定 agent 的 C2 屏幕流推送（Tauri Channel 原始二进制流，替代 33ms 轮询）。
///
/// 后端通过 `FrameSink::subscribe` 挂上单槽 `watch`，每当 2590 回调或 UDP 中继
/// 写入新完整帧即刻推送 `[1 字节 flags][H.264 Annex-B 负载]`；消费端慢时自然跳帧
/// 只拿最新帧，同 agent 重复挂接自动取消旧任务，前端关闭通道时自然退出。
#[tauri::command]
pub async fn screen_stream_attach(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    on_frame: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    let id = parse_agent_id(&agent_id)?;
    let mut sub = state.screen.subscribe(id);
    tracing::info!(agent_id = %agent_id, "C2 屏幕流推送通道已挂接");

    tauri::async_runtime::spawn(async move {
        // 若挂接瞬间槽内已有最新帧，立即补发一帧缩短首帧等待。
        let initial = sub.frames.borrow_and_update().clone();
        if let Some(frame) = initial {
            let wire = encode_wire_frame(frame.flags.bits(), &frame.payload);
            if on_frame.send(tauri::ipc::InvokeResponseBody::Raw(wire)).is_err() {
                return;
            }
        }

        loop {
            tokio::select! {
                biased;
                _ = sub.cancel.changed() => break,
                changed = sub.frames.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let next = sub.frames.borrow_and_update().clone();
                    if let Some(frame) = next {
                        let wire = encode_wire_frame(frame.flags.bits(), &frame.payload);
                        if on_frame.send(tauri::ipc::InvokeResponseBody::Raw(wire)).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
    Ok(())
}

/// 把 flags 字节与 Annex-B 负载拼成线上帧。
///
/// 独立成纯函数是为了让「头部位置、长度、字节顺序」这三件事可被单测钉住，
/// 命令体只负责取帧。
fn encode_wire_frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut wire = Vec::with_capacity(1 + payload.len());
    // 第 0 字节固定是标志位，其余全是编码码流。
    wire.push(flags);
    wire.extend_from_slice(payload);
    wire
}

/// 规范化并解析 agent id：去掉首尾空白与可选 `0x` 前缀，按十六进制转成 `u32`。
///
/// 为什么要白名单校验：snapshot 槽的键是 `u32`，而字符串直接来自前端。
/// 只放十六进制字符可以彻底排除 `../`、`?`、`#` 这类怪输入，
/// 也避免解析器接受 `+`、`-`、空白等不属于 id 的字符。
pub(super) fn parse_agent_id(agent_id: &str) -> Result<u32, String> {
    let trimmed = agent_id.trim();
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    if digits.is_empty() {
        return Err("agent id 不能为空".to_string());
    }
    if digits.len() > AGENT_ID_MAX_DIGITS {
        return Err(format!("agent id 过长（最多 {AGENT_ID_MAX_DIGITS} 位十六进制）"));
    }
    if !digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!("agent id 必须是十六进制：{agent_id}"));
    }
    // 超过 8 位十六进制会溢出 u32；这里与「位数上限」是两回事，必须单独报错。
    u32::from_str_radix(digits, 16).map_err(|_| format!("agent id 超出 32 位范围：{agent_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正常 id 原样通过，`0x` 前缀被剥掉。
    #[test]
    fn accepts_hex_id_with_optional_prefix() {
        assert_eq!(parse_agent_id("0012ab34").expect("应接受"), 0x0012_ab34);
        assert_eq!(parse_agent_id(" 0xDEADBEEF ").expect("应接受"), 0xDEAD_BEEF);
    }

    /// 路径分隔符、查询符与空串必须被拒绝，不能带进快照槽查询。
    #[test]
    fn rejects_path_traversal_and_empty() {
        assert!(parse_agent_id("../agents").is_err());
        assert!(parse_agent_id("").is_err());
        assert!(parse_agent_id("   ").is_err());
        assert!(parse_agent_id("abc?x=1").is_err());
        assert!(parse_agent_id("abc/def").is_err());
    }

    /// 超长 id 拒绝，避免异常长度的参数进入命令层。
    #[test]
    fn rejects_overlong_id() {
        let overlong = "a".repeat(AGENT_ID_MAX_DIGITS + 1);
        assert!(parse_agent_id(&overlong).is_err());
    }

    /// 9 位十六进制数超出 u32 上限，必须报错而不是截断。
    #[test]
    fn rejects_id_wider_than_u32() {
        assert!(parse_agent_id("100000000").is_err());
        // 边界：u32::MAX 本身必须通过。
        assert_eq!(parse_agent_id("FFFFFFFF").expect("应接受"), u32::MAX);
    }

    /// 线上帧 = flags 字节 + 原样负载；无帧走空数组。
    #[test]
    fn wire_frame_prefixes_flags_byte() {
        // 关键帧标志位为 1，负载取 Annex-B 起始码 + SPS 的首字节。
        let wire = encode_wire_frame(1, &[0x00, 0x00, 0x00, 0x01, 0x67]);
        assert_eq!(wire, vec![0x01, 0x00, 0x00, 0x00, 0x01, 0x67]);
        // 空负载只剩标志位，长度必须是 1，不能被当成「没有帧」。
        assert_eq!(encode_wire_frame(0, &[]), vec![0x00]);
    }
}
