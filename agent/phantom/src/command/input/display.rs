//! `CommandInput` 的 X11 注入实现：打开 display、按候选逐个尝试、逐事件调用 XTest。
//!
//! 本文件只做 FFI 与错误转换；坐标换算、按钮映射、滚轮格数等纯逻辑留在父模块
//! `input.rs`，这样单测不必启动 X server 也能覆盖。

use std::ffi::CString;

use red_cell_common::input::{InputBatch, InputEvent, VkKey};
use x11_dl::xlib::{Display, Xlib};
use x11_dl::xtest::Xf86vmode;

use super::super::input_text::{keysym_name, type_text};
use super::super::screenshot::display_candidates;
use super::{
    X_BUTTON_WHEEL_DOWN, X_BUTTON_WHEEL_UP, X_CURRENT_TIME, X_PRESS, X_RELEASE, X_SYNC_DISCARD,
    normalized_to_pixel, wheel_steps, x11_button,
};

/// 逐 display 候选尝试注入整批事件；任一 display 成功即返回。
pub(super) fn inject_batch(batch: &InputBatch) -> Result<(), String> {
    let xlib = Xlib::open().map_err(|e| format!("libX11 不可用: {e}"))?;
    let xtest = Xf86vmode::open().map_err(|e| format!("libXtst 不可用: {e}"))?;
    let mut last_error = String::from("没有可用的 X11 display");

    for candidate in display_candidates() {
        // SAFETY: X11 句柄在 inject_on_display 内部打开并关闭，裸指针不逃逸出该函数；
        // 这里只把批次做只读借用传进去。
        let outcome = unsafe { inject_on_display(&xlib, &xtest, &candidate, batch) };
        match outcome {
            Ok(()) => {
                tracing::debug!(
                    display = candidate.as_str(),
                    seq = batch.seq,
                    events = batch.events.len(),
                    "输入批次已注入"
                );
                return Ok(());
            }
            Err(error) => {
                tracing::debug!(display = candidate.as_str(), %error, "该 display 输入注入失败");
                last_error = error;
            }
        }
    }

    Err(last_error)
}

/// 在单个 X11 display 上注入整批事件。
///
/// # Safety
/// 所有 X11 句柄都在本函数内打开并关闭，裸指针不逃逸出函数作用域。
unsafe fn inject_on_display(
    xlib: &Xlib,
    xtest: &Xf86vmode,
    display: &str,
    batch: &InputBatch,
) -> Result<(), String> {
    let display_cstr =
        CString::new(display).map_err(|_| format!("display 字符串含 NUL 字节: {display:?}"))?;

    // SAFETY: display_cstr 在整个函数期间存活；返回值非空时由函数末尾关闭。
    let disp = unsafe { (xlib.XOpenDisplay)(display_cstr.as_ptr()) };
    if disp.is_null() {
        return Err(format!("XOpenDisplay 失败: {display:?}"));
    }

    let screen = unsafe { (xlib.XDefaultScreen)(disp) };
    let width = unsafe { (xlib.XDisplayWidth)(disp, screen) };
    let height = unsafe { (xlib.XDisplayHeight)(disp, screen) };

    let result = unsafe { apply_events(xlib, xtest, disp, screen, width, height, &batch.events) };

    // 无论成功失败都要把队列刷完再关连接，避免最后的按键停在「按下」状态。
    unsafe {
        (xlib.XSync)(disp, X_SYNC_DISCARD);
        (xlib.XCloseDisplay)(disp);
    }

    result
}

/// 按滚轮增量注入若干格，每格都是一次按下 + 抬起。
///
/// # Safety
/// `disp` 必须是 [`Xlib::XOpenDisplay`] 返回且尚未关闭的有效句柄。
unsafe fn apply_wheel(xtest: &Xf86vmode, disp: *mut Display, delta: i16) -> Result<(), String> {
    let steps = wheel_steps(delta);
    if steps == 0 {
        return Ok(());
    }
    // 符号决定方向：正数向上（按钮 4），负数向下（按钮 5）。
    let button = if delta > 0 { X_BUTTON_WHEEL_UP } else { X_BUTTON_WHEEL_DOWN };

    for _ in 0..steps {
        // SAFETY: disp 有效；button 是 X11 定义的滚轮按钮号。
        let pressed =
            unsafe { (xtest.XTestFakeButtonEvent)(disp, button, X_PRESS, X_CURRENT_TIME) };
        if pressed == 0 {
            return Err(format!("滚轮按下失败: delta={delta}"));
        }
        // SAFETY: 同上；按下成功后必须补发抬起，否则滚轮会停在按下态。
        let released =
            unsafe { (xtest.XTestFakeButtonEvent)(disp, button, X_RELEASE, X_CURRENT_TIME) };
        if released == 0 {
            return Err(format!("滚轮抬起失败: delta={delta}"));
        }
    }

    Ok(())
}

/// 注入一次键盘按下 / 抬起事件。
///
/// 键码来源是 [`VkKey`] 对应的 X11 keysym 名，再经 `XStringToKeysym` +
/// `XKeysymToKeycode` 落到当前布局的键码。布局里没有该键时报错而不是静默丢弃，
/// 否则用户会以为「按键没反应」却查不出原因。
///
/// # Safety
/// `disp` 必须是 [`Xlib::XOpenDisplay`] 返回且尚未关闭的有效句柄。
unsafe fn type_vk_key(
    xlib: &Xlib,
    xtest: &Xf86vmode,
    disp: *mut Display,
    vk: u16,
    down: bool,
) -> Result<(), String> {
    let key = VkKey::from_vk(vk).ok_or_else(|| format!("不支持的虚拟键码 0x{vk:04X}"))?;
    let name = keysym_name(key);
    let name_cstr = CString::new(name).map_err(|_| format!("键名含 NUL 字节: {name:?}"))?;
    // SAFETY: name_cstr 在调用期间存活；XStringToKeysym 只读不持有。
    let keysym = unsafe { (xlib.XStringToKeysym)(name_cstr.as_ptr()) };
    if keysym == 0 {
        return Err(format!("X11 无法解析键名: {name}"));
    }
    // SAFETY: disp 有效；XKeysymToKeycode 只读键盘映射。
    let keycode = unsafe { (xlib.XKeysymToKeycode)(disp, keysym) };
    if keycode == 0 {
        return Err(format!("当前键盘布局没有该键: {name}（VK 0x{vk:04X}）"));
    }

    let flag = if down { X_PRESS } else { X_RELEASE };
    // SAFETY: disp 有效，keycode 来自 XKeysymToKeycode 的查询结果。
    let ok = unsafe { (xtest.XTestFakeKeyEvent)(disp, u32::from(keycode), flag, X_CURRENT_TIME) };
    if ok == 0 {
        return Err(format!("键盘事件注入失败: {name}（down={down}）"));
    }

    Ok(())
}

/// 按顺序注入一批事件。
///
/// # Safety
/// `disp` 必须是 [`XOpenDisplay`] 返回且尚未关闭的有效句柄。
unsafe fn apply_events(
    xlib: &Xlib,
    xtest: &Xf86vmode,
    disp: *mut Display,
    screen: i32,
    width: i32,
    height: i32,
    events: &[InputEvent],
) -> Result<(), String> {
    for event in events {
        match event {
            InputEvent::MouseMoveAbsolute { x, y } => {
                let px = normalized_to_pixel(*x, width);
                let py = normalized_to_pixel(*y, height);
                let ok =
                    unsafe { (xtest.XTestFakeMotionEvent)(disp, screen, px, py, X_CURRENT_TIME) };
                if ok == 0 {
                    return Err(format!("鼠标绝对移动失败: ({px}, {py})"));
                }
            }
            InputEvent::MouseMoveRelative { dx, dy } => {
                let ok = unsafe {
                    (xtest.XTestFakeRelativeMotionEvent)(
                        disp,
                        screen,
                        i32::from(*dx),
                        i32::from(*dy),
                        X_CURRENT_TIME,
                    )
                };
                if ok == 0 {
                    return Err(format!("鼠标相对移动失败: ({dx}, {dy})"));
                }
            }
            InputEvent::MouseButton { button, down } => {
                let x_button = x11_button(*button);
                let flag = if *down { X_PRESS } else { X_RELEASE };
                let ok =
                    unsafe { (xtest.XTestFakeButtonEvent)(disp, x_button, flag, X_CURRENT_TIME) };
                if ok == 0 {
                    return Err(format!("鼠标按键注入失败: {button:?}（X11 按钮 {x_button}）"));
                }
            }
            InputEvent::Wheel { delta } => unsafe { apply_wheel(xtest, disp, *delta)? },
            InputEvent::Key { vk, down } => unsafe { type_vk_key(xlib, xtest, disp, *vk, *down)? },
            InputEvent::Text { text } => unsafe { type_text(xlib, xtest, disp, text)? },
        }
    }

    Ok(())
}
