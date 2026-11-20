//! `CommandInput`（ID 2600）：Linux 桌面输入注入。
//!
//! 载荷由 `common::input::decode` 严格解析（大端 `[seq u32][count u8][events...]`），
//! 逐条事件经 X11 的 XTest 扩展注入当前桌面：鼠标移动、按键、滚轮、键盘、文本。
//!
//! # 为什么不回成功回执
//!
//! 屏幕控制前端按 8～16 ms 一批合批下发（见 `common::input::batch`）。每批都回
//! 一条 callback 会把 agent 控制通道刷满，操作反而变卡。因此成功路径只写 debug
//! 日志、不产生 callback；只有解码失败或注入失败才回 `PendingCallback::Error`，
//! 让前端能提示用户，而不是静默丢事件。
//!
//! # 平台限制与兜底
//!
//! XTest 只对 X11 会话生效：跑在 XWayland 里的窗口能收到，纯 Wayland 原生
//! 会话没有 X 服务器，`XOpenDisplay` 必然失败。因此注入分两级：
//!
//! 1. 先走 XTest（见 `display` 模块）；
//! 2. XTest 失败时回落 `/dev/uinput` 虚拟输入设备（见 `uinput` 模块），由内核
//!    libinput 直接投递给当前焦点窗口，不依赖图形协议。
//!
//! 后端选择只看「这一批 XTest 有没有成功」，**不看** `XDG_SESSION_TYPE`：
//! XWayland 会话下 XTest 通常可用，先试一次比读环境变量猜更准，也能避免环境
//! 变量缺失时误判。两边都失败时合并原因报 `XTest 失败: ...; uinput 失败: ...`。
//!
//! uinput 需要 `/dev/uinput` 可写（root 或 `input` 组），并且按物理 QWERTY
//! 键位映射，非 ASCII 文本无法注入；细节见 `uinput` 模块头部说明。

use red_cell_common::input::{
    INPUT_COORD_MAX, INPUT_WHEEL_DELTA_UNIT, InputBatch, MouseButton, decode,
};

use crate::error::PhantomError;

use super::PhantomState;
use super::types::PendingCallback;

mod display;
mod uinput;

use self::display::inject_batch as inject_batch_x11;

/// XTest 事件的时间戳占位值：0 表示「立即生效」，由 X 服务器打进当前时间。
const X_CURRENT_TIME: u64 = 0;

/// XTest 按键 / 按钮事件的「按下」标志。
const X_PRESS: i32 = 1;

/// XTest 按键 / 按钮事件的「抬起」标志。
const X_RELEASE: i32 = 0;

/// `XSync` 的丢弃参数：0 表示把已排队的请求全部发完，并丢弃服务端回复。
const X_SYNC_DISCARD: i32 = 0;

/// X11 鼠标按钮编号：左键。X11 与协议都用 1，直接透传。
const X_BUTTON_LEFT: u32 = 1;

/// X11 鼠标按钮编号：中键。X11 是 2，协议编号是 3，必须显式转换。
const X_BUTTON_MIDDLE: u32 = 2;

/// X11 鼠标按钮编号：右键。X11 是 3，协议编号是 2，必须显式转换。
const X_BUTTON_RIGHT: u32 = 3;

/// X11 鼠标按钮编号：滚轮向上，按一下滚动一格。
const X_BUTTON_WHEEL_UP: u32 = 4;

/// X11 鼠标按钮编号：滚轮向下。
const X_BUTTON_WHEEL_DOWN: u32 = 5;

/// X11 鼠标按钮编号：侧键 X1（对应协议编号 4）。
const X_BUTTON_X1: u32 = 8;

/// X11 鼠标按钮编号：侧键 X2（对应协议编号 5）。
const X_BUTTON_X2: u32 = 9;

/// 单个滚轮事件最多展开的格子数。
///
/// 出处：协议 `delta` 是 i16，理论最大 32767 相当于 273 格。一次真滚 273 格
/// 没有实际意义，限制 20 格既能覆盖快速滚动，又不会在目标桌面刷出上千个事件。
const MAX_WHEEL_STEPS: i32 = 20;

/// 处理 `CommandInput`（ID 2600）。
///
/// 解码失败和注入失败都会转成 `PendingCallback::Error`，函数本身返回 `Ok(())`，
/// 以免单批输入失败被上层当成致命错误中断整个任务循环。
pub(super) async fn execute_input(
    payload: &[u8],
    request_id: u32,
    state: &mut PhantomState,
) -> Result<(), PhantomError> {
    let batch = match decode(payload) {
        Ok(batch) => batch,
        Err(error) => {
            tracing::warn!(request_id, %error, "输入批次解码失败");
            state.queue_callback(PendingCallback::Error {
                request_id,
                text: format!("输入批次解码失败: {error}"),
            });
            return Ok(());
        }
    };

    let seq = batch.seq;
    let event_count = batch.events.len();
    // X11 调用是同步 FFI，放进阻塞线程避免卡住 Tokio 调度器。
    let injected = tokio::task::spawn_blocking(move || inject_batch(&batch)).await;

    match injected {
        Ok(Ok(())) => {
            tracing::debug!(
                request_id,
                seq,
                event_count,
                session_type = current_session_type(),
                "输入批次注入成功"
            );
        }
        Ok(Err(error)) => {
            tracing::warn!(
                request_id,
                seq,
                event_count,
                session_type = current_session_type(),
                %error,
                "输入批次注入失败"
            );
            state.queue_callback(PendingCallback::Error {
                request_id,
                text: format!("输入注入失败: {error}"),
            });
        }
        Err(join_error) => {
            tracing::warn!(request_id, seq, %join_error, "输入注入线程异常退出");
            state.queue_callback(PendingCallback::Error {
                request_id,
                text: format!("输入注入线程异常: {join_error}"),
            });
        }
    }

    Ok(())
}

/// 会话类型：Wayland 原生。仅用于日志与错误文案，不参与后端选择。
const SESSION_WAYLAND: &str = "wayland";

/// 会话类型：X11（含 XWayland）。
const SESSION_X11: &str = "x11";

/// 会话类型：两个环境变量都不可用，无法判断。
const SESSION_UNKNOWN: &str = "unknown";

/// 注入一整批事件：先 XTest，失败再回落 uinput。
///
/// 不按 `XDG_SESSION_TYPE` / `DISPLAY` 预先选后端：XWayland 会话下 XTest 依然
/// 可用，先试一次比读环境变量猜更可靠；纯 Wayland 下 XTest 会立刻失败，回落
/// 的代价只有一次 dlopen + `XOpenDisplay`。
///
/// 注意：XTest 若在批次中途失败，已经生效的前几条事件会被 uinput 重放一遍。
/// 移动与按键重放基本幂等，宁可重复也不能丢——否则「按了一半」的键会卡在
/// 目标机上。
fn inject_batch(batch: &InputBatch) -> Result<(), String> {
    match inject_batch_x11(batch) {
        Ok(()) => Ok(()),
        Err(x11_error) => {
            tracing::debug!(%x11_error, "XTest 注入失败，回落到 uinput");
            uinput::inject_batch(batch).map_err(|uinput_error| {
                format!("XTest 失败: {x11_error}; uinput 失败: {uinput_error}")
            })
        }
    }
}

/// 当前会话类型，只用于日志和错误文案。
///
/// 优先信任 `XDG_SESSION_TYPE`；它缺失时（容器、SSH 转发、精简桌面）再用
/// `WAYLAND_DISPLAY` / `DISPLAY` 是否存在兜底。
fn current_session_type() -> &'static str {
    session_type_from(|key| std::env::var(key).ok())
}

/// [`current_session_type`] 的纯函数版本：环境读取由调用方注入，便于单测。
fn session_type_from(lookup: impl Fn(&str) -> Option<String>) -> &'static str {
    match lookup("XDG_SESSION_TYPE").as_deref() {
        Some("wayland") => SESSION_WAYLAND,
        Some("x11") => SESSION_X11,
        Some(_) => SESSION_UNKNOWN,
        None => {
            if lookup("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty()) {
                SESSION_WAYLAND
            } else if lookup("DISPLAY").is_some_and(|value| !value.is_empty()) {
                SESSION_X11
            } else {
                SESSION_UNKNOWN
            }
        }
    }
}
/// 把协议的 0..=65535 归一化坐标换算成 X11 像素坐标。
///
/// 乘数取 `extent - 1`：归一化最大值 65535 恰好吃满最后一个像素，0 落在第一个
/// 像素，两端都可达。`extent <= 0` 说明 display 报告了非法尺寸，退化为 0，
/// 避免除零和负坐标把事件注入到屏外。
fn normalized_to_pixel(value: u16, extent: i32) -> i32 {
    if extent <= 0 {
        return 0;
    }
    let span = i64::from(extent) - 1;
    (i64::from(value) * span / i64::from(INPUT_COORD_MAX)) as i32
}

/// 协议按钮编号 → X11 按钮编号。
///
/// 两套编号只有左键一致：协议是 `Middle=3 / Right=2`，X11 是
/// `Middle=2 / Right=3`，顺序正好相反，必须显式换；侧键协议 4/5 对应 X11 8/9。
/// 直接透传会把右键变成中键，所以这里不做 `as` 转换。
fn x11_button(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => X_BUTTON_LEFT,
        MouseButton::Middle => X_BUTTON_MIDDLE,
        MouseButton::Right => X_BUTTON_RIGHT,
        MouseButton::X1 => X_BUTTON_X1,
        MouseButton::X2 => X_BUTTON_X2,
    }
}

/// 把协议滚轮增量换算成 X11 的「格」数。
///
/// 协议单位是 Windows `WHEEL_DELTA`（120 为向上一格）。先加宽到 i32 再取绝对值，
/// 否则 `i16::MIN` 直接 `abs()` 会溢出 panic。结果至少 1 格、最多
/// [`MAX_WHEEL_STEPS`] 格：不足一格的真实滚动不该被丢掉，超长滚动也不该刷屏。
fn wheel_steps(delta: i16) -> i32 {
    if delta == 0 {
        return 0;
    }
    let magnitude = i32::from(delta).abs() / i32::from(INPUT_WHEEL_DELTA_UNIT);
    magnitude.clamp(1, MAX_WHEEL_STEPS)
}

#[cfg(test)]
mod tests;
