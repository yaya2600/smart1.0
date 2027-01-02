//! 2600 输入注入 handler。
//!
//! 线上格式见 `common/src/input/codec.rs`：`[seq: u32][count: u8][事件...]`，
//! 全部大端。坐标是 0..65535 的归一化值，正好对应
//! `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` 的原生取值范围。
//!
//! Windows 上 HTTP `CommandInput` 交给 BOF `input.o`（master 资产）；屏幕流
//! 期间的 KCP 实时 2600 由独立插件 `input-rt`（`plugins/input-plugin`）处理。
//! agent 只保留当前采集显示器矩形状态，并在转交批次前附 17 字节上下文头。

use std::sync::Mutex;

use tracing::{debug, warn};

use super::DispatchResult;
use super::error_output_response;

/// 当前正在推流的显示器桌面矩形 `(left, top, right, bottom)`。
///
/// 多显示器场景下，画布传来的 `0..=65535` 坐标相对于当前被采集的那块屏幕；
/// 注入 `SendInput(MOUSEEVENTF_VIRTUALDESK)` 前按该矩形换算到整块虚拟桌面坐标，
/// 避免双屏时点击全部偏移到两块屏拼接后的错误位置。
static ACTIVE_MONITOR_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

/// 更新当前屏幕流对应的显示器矩形（停流或切回单屏未知区域时传 `None`）。
pub(crate) fn set_active_monitor_rect(rect: Option<(i32, i32, i32, i32)>) {
    let mut slot = ACTIVE_MONITOR_RECT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = rect;
}

/// 读取当前屏幕流对应的显示器矩形。
#[cfg(windows)]
fn active_monitor_rect() -> Option<(i32, i32, i32, i32)> {
    *ACTIVE_MONITOR_RECT.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ─── COMMAND_INPUT (2600) ────────────────────────────────────────────────────

/// 2600 输入 BOF 的 COFF 目标文件，编译自 `bofs/input/input.c`。
///
/// 仅测试构建直接读取 `.o` 校验 COFF 头；生产构建从 master 下发的资产缓存取。
#[cfg(test)]
static INPUT_BOF_OBJECT: std::sync::LazyLock<Vec<u8>> =
    std::sync::LazyLock::new(|| include_bytes!("../../bofs/input/input.o").to_vec());

/// 处理一条 `CommandInput` 任务：Windows 上走 BOF `input.o`，非 Windows 回报不支持。
pub(super) fn handle_input(payload: &[u8], memory_alloc: u32) -> DispatchResult {
    let batch = match red_cell_common::input::decode(payload) {
        Ok(batch) => batch,
        Err(error) => {
            warn!(%error, "CommandInput: 批次解码失败");
            return error_output_response(&format!("CommandInput: {error}"));
        }
    };

    debug!(seq = batch.seq, events = batch.events.len(), "CommandInput: 收到输入批次");

    #[cfg(windows)]
    {
        match run_input_bof(payload, memory_alloc) {
            Ok(()) => DispatchResult::Ignore,
            Err(message) => {
                warn!(seq = batch.seq, %message, "CommandInput: 内联注入失败");
                error_output_response(&message)
            }
        }
    }

    #[cfg(not(windows))]
    {
        match imp::apply(&batch) {
            Ok(()) => DispatchResult::Ignore,
            Err(message) => {
                warn!(seq = batch.seq, %message, "CommandInput: 注入失败");
                error_output_response(&message)
            }
        }
    }
}

/// 为实时输入插件组装上下文头：
/// `[has_rect u8][left/top/right/bottom i32 LE]` + 原始 2600 批次字节。
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) fn realtime_envelope(payload: &[u8]) -> Vec<u8> {
    let mut envelope = Vec::with_capacity(17 + payload.len());
    match active_monitor_rect() {
        Some((left, top, right, bottom)) => {
            envelope.push(1);
            for value in [left, top, right, bottom] {
                envelope.extend_from_slice(&value.to_le_bytes());
            }
        }
        None => {
            envelope.push(0);
            envelope.extend_from_slice(&[0u8; 16]);
        }
    }
    envelope.extend_from_slice(payload);
    envelope
}

/// 用 BOF 执行一次输入注入。
///
/// `Ok(())` 是成功且静默；`Err` 是加载器/符号/异常失败或 BOF 自己报出的
/// 参数错误、SendInput 注入条数不符。失败不再回落原生实现。
#[cfg(windows)]
fn run_input_bof(payload: &[u8], memory_alloc: u32) -> Result<(), String> {
    use crate::coffeeldr::{
        BOF_CALLBACK_OUTPUT, BOF_COULD_NOT_RUN, BOF_EXCEPTION, BOF_RAN_OK, BOF_SYMBOL_NOT_FOUND,
    };

    let object = super::asset::object("input")?;
    let result =
        crate::coffeeldr::coffee_execute_with_profile("go", &object, payload, false, memory_alloc);
    let mut ran_ok = false;
    let mut message: Option<String> = None;

    for callback in &result.callbacks {
        match callback.callback_type {
            // 约定：成功时 BOF 一个字都不输出；出现 OUTPUT 就是错误文本。
            // payload 前 4 字节是小端长度，后面是 UTF-8 正文。
            BOF_CALLBACK_OUTPUT => {
                if callback.payload.len() >= 4 {
                    let len = u32::from_le_bytes([
                        callback.payload[0],
                        callback.payload[1],
                        callback.payload[2],
                        callback.payload[3],
                    ]) as usize;
                    let body = &callback.payload[4..];
                    let take = len.min(body.len());
                    if message.is_none() {
                        message = Some(String::from_utf8_lossy(&body[..take]).into_owned());
                    }
                }
            }
            BOF_RAN_OK => ran_ok = true,
            BOF_COULD_NOT_RUN => {
                return Err("内联执行不可用（加载器或符号解析失败）".to_owned());
            }
            BOF_SYMBOL_NOT_FOUND => {
                return Err("内联执行符号解析失败".to_owned());
            }
            BOF_EXCEPTION => {
                return Err("内联执行异常".to_owned());
            }
            other => debug!(callback_type = other, "CommandInput: 忽略未知 BOF 回调"),
        }
    }

    if let Some(text) = message {
        return Err(text);
    }
    if ran_ok {
        return Ok(());
    }
    // 既没有完成标记也没有错误文本：加载器行为异常，直接判失败。
    Err("内联执行未返回完成标记".to_owned())
}
// ─── 非 Windows 实现 ─────────────────────────────────────────────────────────

#[cfg(not(windows))]
mod imp {
    use red_cell_common::input::InputBatch;

    /// 非 Windows 平台没有 `SendInput`：如实回报不支持，不做静默丢弃。
    pub(super) fn apply(_batch: &InputBatch) -> Result<(), String> {
        Err("CommandInput: 当前平台不支持输入注入".to_string())
    }
}

// ─── BOF 结构测试 ────────────────────────────────────────────────────────────

#[cfg(all(test, windows))]
mod bof_tests {
    use super::{INPUT_BOF_OBJECT, run_input_bof};

    /// COFF 头：机种必须是 x86-64（0x8664），节数不能为 0。
    ///
    /// 编译脚本回退到 MSVC 时仍然产出 COFF；这条测试防的是误提交
    /// ELF / PE 可执行文件或空文件。
    #[test]
    fn input_bof_is_x64_coff() {
        assert!(INPUT_BOF_OBJECT.len() > 20, "BOF 目标文件过短");
        let machine = u16::from_le_bytes([INPUT_BOF_OBJECT[0], INPUT_BOF_OBJECT[1]]);
        let sections = u16::from_le_bytes([INPUT_BOF_OBJECT[2], INPUT_BOF_OBJECT[3]]);
        assert_eq!(machine, 0x8664, "BOF 必须是 x86-64 COFF，请用 build-bof.ps1 重新生成");
        assert!(sections > 0, "BOF 至少要有一个节");
    }

    /// 单次 BOF 装载 + 参数校验的耗时基准（默认忽略，需要手动开启）。
    ///
    /// 用 count = 0 的非法批次，参数校验阶段就返回，不会真的调用 SendInput。
    #[test]
    #[ignore = "性能基准，手动运行：cargo test -p specter --lib input_bof_load_bench -- --ignored --test-threads=1"]
    fn input_bof_load_bench() {
        use std::time::Instant;

        let payload = [0u8, 0, 0, 0, 0];
        let start = Instant::now();
        for _ in 0..500 {
            let _ = run_input_bof(&payload, 0);
        }
        let per_call = start.elapsed() / 500;
        println!("input BOF 单次装载约 {per_call:?}");
        assert!(per_call.as_millis() < 50, "单次装载超过 50ms，应该给加载器加镜像缓存");
    }
}
