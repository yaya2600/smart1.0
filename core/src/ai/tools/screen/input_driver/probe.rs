//! 画面判定的轮询循环：等基准帧、等变化帧。
//!
//! 为什么单独成文件：`mod.rs` 只做「计划步骤 → 输入事件」的翻译，
//! 这里只认 [`CoreCommand::RdpProbe`] 的返回；两件事拆开后各自可读、
//! 各自守行数。
//!
//! 边界：本模块不认识 `expect` 文案，只按矩形和 `changed` 字段判断；
//! 文案解析在 `screen::expect`，避免两处各写一套口径。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ai::types::ToolError;
use crate::remote::RDP_FRAME_PENDING;

use super::super::super::runtime::{CoreCommand, CoreDispatch};

/// 轮询的最小让步时间。
///
/// 生产间隔由调用方给（默认 200 ms）；测试把间隔置 0 时仍让出 1 ms，
/// 否则超时用例会变成纯 CPU 空转。
const MIN_POLL_MS: u64 = 1;

/// 等一个可作基准的帧：`Ok(true)` 表示基准已记录，`Ok(false)` 表示超时。
///
/// `RDP_FRAME_PENDING` 是「会话刚打开、第一帧还没到」的瞬态信号，
/// 继续轮询；其它错误原样上抛，由执行器判死。
pub(super) async fn wait_baseline(
    core: &dyn CoreDispatch,
    session_id: u64,
    rect: Option<(u16, u16, u16, u16)>,
    deadline: Instant,
    poll_ms: u64,
) -> Result<bool, ToolError> {
    loop {
        match core.dispatch(CoreCommand::RdpProbe { session_id, reset: true, rect }).await {
            Ok(_) => return Ok(true),
            Err(error) if error.code == RDP_FRAME_PENDING => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        pause(poll_ms).await;
    }
}

/// 等基准帧之后的变化：`Ok(true)` 表示达到判定阈值，`Ok(false)` 表示超时。
pub(super) async fn wait_change(
    core: &dyn CoreDispatch,
    session_id: u64,
    rect: Option<(u16, u16, u16, u16)>,
    deadline: Instant,
    poll_ms: u64,
) -> Result<bool, ToolError> {
    loop {
        match core.dispatch(CoreCommand::RdpProbe { session_id, reset: false, rect }).await {
            Ok(value) => {
                if changed_flag(&value)? {
                    return Ok(true);
                }
            }
            Err(error) if error.code == RDP_FRAME_PENDING => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        pause(poll_ms).await;
    }
}

/// 从判定返回里取 `changed`。
///
/// 字段缺失按协议漂移报错，而不是静默当成「没变化」——后者会让每一步
/// 都白等到超时，排查成本更高。
fn changed_flag(value: &Value) -> Result<bool, ToolError> {
    value.get("changed").and_then(Value::as_bool).ok_or_else(|| {
        ToolError::api(
            "RDP_PROBE_BAD_RESPONSE",
            format!("画面判定返回缺少布尔字段 `changed`：{value}"),
        )
    })
}

/// 轮询间隔；0 也至少让出 1 ms。
async fn pause(poll_ms: u64) {
    tokio::time::sleep(Duration::from_millis(poll_ms.max(MIN_POLL_MS))).await;
}
