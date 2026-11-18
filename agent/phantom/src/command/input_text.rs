//! 文本与特殊键注入辅助：把键盘事件翻译成 X11 keysym 并交给 XTest 按下。
//!
//! 单独成文件的原因：Unicode 文本注入要做「临时键盘映射」——把目标字符挂到
//! 一个空闲键码上，按下、抬起，再把原映射写回。这段逻辑和 `input.rs` 里
//! 的鼠标 / 滚轮注入彼此独立，拆开后两份文件都保持在 300 非空行以内。
//!
//! # 键名映射
//!
//! [`keysym_name`] 输出的是 X11 `keysymdef.h` 里的标准键名（例如 `Return`、
//! `Prior`、`Super_L`），不是 `VkKey::logical_name`。后者是协议内部的可读名，
//! 与 X11 的拼写不同（`Space` / `space`、`ArrowLeft` / `Left`），不能混用。

mod keysym;

pub(super) use self::keysym::keysym_name;

use std::ffi::{CString, c_void};
use std::os::raw::{c_int, c_uchar, c_ulong};

use x11_dl::xlib::{Display, Xlib};
use x11_dl::xtest::Xf86vmode;

/// XTest 事件的时间戳占位值：0 表示由 X 服务器取当前时间。
const X_CURRENT_TIME: u64 = 0;

/// XTest 按键事件的「按下」标志。
const X_PRESS: i32 = 1;

/// XTest 按键事件的「抬起」标志。
const X_RELEASE: i32 = 0;

/// `XSync` 的丢弃参数：0 表示发完队列并丢弃服务端回复。
const X_SYNC_DISCARD: i32 = 0;

/// Unicode keysym 基址，取值 `0x01000000`。
///
/// 出处：X11 `X11/keysymdef.h` 的 `XK_Unicode` 约定——`基址 | 码点` 即一个
/// 合法 Unicode keysym，可绕开当前键盘布局直接注入任意码点。
const UNICODE_KEYSYM_BASE: u64 = 0x0100_0000;

/// ASCII 可打印字符下界（空格）。
const ASCII_PRINTABLE_MIN: u32 = 0x20;

/// ASCII 可打印字符上界（波浪号）。
const ASCII_PRINTABLE_MAX: u32 = 0x7E;

/// 回车字符：文本里出现时按一次 Return 键。
const CHAR_CARRIAGE_RETURN: char = '\r';

/// 换行字符：文本里出现时按一次 Return 键。
const CHAR_LINE_FEED: char = '\n';

/// 制表字符：文本里出现时按一次 Tab 键。
const CHAR_TAB: char = '\t';

/// 空格字符：需要走 X11 的具名键 `space`。
///
/// 单字符 " " 虽然也能被部分 Xlib 实现当成 Latin-1 keysym 解析，但这是
/// 实现细节而非文档约定；显式走 `space` 键名在任意 Xlib 版本上行为一致。
const CHAR_SPACE: char = ' ';

/// X11 键名：回车。
const XK_NAME_RETURN: &str = "Return";

/// X11 键名：制表。
const XK_NAME_TAB: &str = "Tab";

/// X11 键名：空格。注意全小写。
const XK_NAME_SPACE: &str = "space";

/// `disp` 必须是 [`Xlib::XOpenDisplay`] 返回且尚未关闭的有效句柄。
pub(super) unsafe fn type_text(
    xlib: &Xlib,
    xtest: &Xf86vmode,
    disp: *mut Display,
    text: &str,
) -> Result<(), String> {
    // 空串是合法输入（前端在纯修饰键事件里可能下发空文本），直接返回成功。
    if text.is_empty() {
        return Ok(());
    }

    // 逐字符处理：换行 / 制表走具名键，ASCII 可打印走布局键码，
    // 其余码点走 Unicode keysym（不依赖目标键盘布局）。
    for character in text.chars() {
        match character {
            CHAR_CARRIAGE_RETURN => continue,
            CHAR_LINE_FEED => unsafe { type_named_key(xlib, xtest, disp, XK_NAME_RETURN)? },
            CHAR_TAB => unsafe { type_named_key(xlib, xtest, disp, XK_NAME_TAB)? },
            CHAR_SPACE => unsafe { type_named_key(xlib, xtest, disp, XK_NAME_SPACE)? },
            _ if is_ascii_printable(character) => {
                // ASCII 单字符本身就是合法的 keysym 名，先在当前布局里找键码。
                let buffer = [character as u8];
                let name = CString::new(&buffer[..])
                    .map_err(|_| format!("ASCII 字符转换失败: {character:?}"))?;
                // SAFETY: name 是已完成的 C 字符串，函数只读不持有。
                let keysym = unsafe { (xlib.XStringToKeysym)(name.as_ptr()) };
                if keysym == 0 {
                    return Err(format!("X11 无法解析字符: {character:?}"));
                }
                unsafe { type_keysym(xlib, xtest, disp, keysym)? };
            }
            _ => {
                // 非 ASCII：直接构造 Unicode keysym，不依赖键盘布局。
                let keysym = UNICODE_KEYSYM_BASE | u64::from(character as u32);
                unsafe { type_keysym(xlib, xtest, disp, keysym)? };
            }
        }
    }

    Ok(())
}

/// 判断字符是否落在 ASCII 可打印区间。
fn is_ascii_printable(character: char) -> bool {
    let code = character as u32;
    (ASCII_PRINTABLE_MIN..=ASCII_PRINTABLE_MAX).contains(&code)
}

/// 解析标准键名并注入一次完整的「按下 + 抬起」。
unsafe fn type_named_key(
    xlib: &Xlib,
    xtest: &Xf86vmode,
    disp: *mut Display,
    name: &str,
) -> Result<(), String> {
    let name_cstr = CString::new(name).map_err(|_| format!("键名含 NUL 字节: {name:?}"))?;
    // SAFETY: name_cstr 在调用期间存活，XStringToKeysym 只读。
    let keysym = unsafe { (xlib.XStringToKeysym)(name_cstr.as_ptr()) };
    if keysym == 0 {
        return Err(format!("X11 无法解析键名: {name}"));
    }
    unsafe { type_keysym(xlib, xtest, disp, keysym) }
}

/// 把一个 keysym 注入成「按下 + 抬起」。
///
/// 当前布局已有该键码时直接注入；没有时临时占用最大键码，把 keysym 写进该键码
/// 后注入，并在离开作用域时无条件还原原映射（含错误分支）。
unsafe fn type_keysym(
    xlib: &Xlib,
    xtest: &Xf86vmode,
    disp: *mut Display,
    keysym: c_ulong,
) -> Result<(), String> {
    // SAFETY: disp 句柄有效；XKeysymToKeycode 无副作用。
    let keycode = unsafe { (xlib.XKeysymToKeycode)(disp, keysym) };
    if keycode != 0 {
        return unsafe { press_release(xtest, disp, keycode, keysym) };
    }

    // 布局里没有这个 keysym：借最大键码做临时映射。
    let mut min_keycode: c_int = 0;
    let mut max_keycode: c_int = 0;
    // SAFETY: 两个输出指针都指向本函数栈上的可写变量。
    let ranged = unsafe { (xlib.XDisplayKeycodes)(disp, &mut min_keycode, &mut max_keycode) };
    if ranged == 0 || min_keycode <= 0 || max_keycode <= min_keycode {
        return Err(format!("无法取得键盘键码范围（keysym 0x{keysym:X}）"));
    }
    // XChangeKeyboardMapping 的键码参数是 c_int，XGetKeyboardMapping 要 c_uchar：
    // 这里先按 uchar 收窄一次，越界说明 XDisplayKeycodes 返回了异常值。
    let temporary_keycode =
        c_uchar::try_from(max_keycode).map_err(|_| format!("键码越界: {max_keycode}"))?;

    // 备份临时键码现有的一整行 keysym，稍后由守卫原样写回。

    // keysyms_per_keycode 由服务器填写，代表该键码一行有几个 keysym 槽位。
    let mut keysyms_per_keycode: c_int = 0;
    // SAFETY: temporary_keycode 来自 XDisplayKeycodes 的有效范围；返回值由 XFree 释放。
    let backup =
        unsafe { (xlib.XGetKeyboardMapping)(disp, temporary_keycode, 1, &mut keysyms_per_keycode) };
    if backup.is_null() || keysyms_per_keycode <= 0 {
        if !backup.is_null() {
            // SAFETY: backup 是本函数刚取得的 X 服务器分配内存。
            unsafe { (xlib.XFree)(backup.cast::<c_void>()) };
        }
        return Err(format!("无法读取临时键码的现有映射（keysym 0x{keysym:X}）"));
    }

    // 守卫接管 backup 的生命周期：任何返回路径都会先还原映射再释放内存。
    let _guard = KeyboardMappingGuard {
        xlib,
        disp,
        keycode: c_int::from(temporary_keycode),
        keysyms_per_keycode,
        backup,
    };

    // 备份数组长度由服务器给出的 keysyms_per_keycode 决定；转不成 usize 说明数值异常。
    let slots = usize::try_from(keysyms_per_keycode)
        .map_err(|_| format!("keysyms_per_keycode 越界: {keysyms_per_keycode}"))?;
    // 整行槽位都填同一个 keysym：无论目标端取第几层（无修饰 / Shift / AltGr），
    // 按下去都产出同一个字符。
    let mut replacement = vec![keysym; slots];
    // SAFETY: replacement 长度等于 keysyms_per_keycode；keycode 在有效范围内。
    let applied = unsafe {
        (xlib.XChangeKeyboardMapping)(
            disp,
            c_int::from(temporary_keycode),
            keysyms_per_keycode,
            replacement.as_mut_ptr(),
            1,
        )
    };
    // 返回 0 表示服务器拒绝了映射请求，此时守卫仍会写回备份，不会污染布局。
    if applied == 0 {
        return Err(format!("临时键盘映射失败（keysym 0x{keysym:X}）"));
    }
    // SAFETY: disp 有效；先把映射请求刷到服务器再按键。
    unsafe { (xlib.XSync)(disp, X_SYNC_DISCARD) };

    // 映射已生效并同步到服务器，按一次该临时键码即可产出目标字符。
    unsafe { press_release(xtest, disp, temporary_keycode, keysym) }
}

/// 对指定键码发一次按下和抬起。
unsafe fn press_release(
    xtest: &Xf86vmode,
    disp: *mut Display,
    keycode: c_uchar,
    keysym: c_ulong,
) -> Result<(), String> {
    // XTest 的键码参数是 c_uint，先做一次无损加宽，避免每处都写 as。
    let code = u32::from(keycode);
    // SAFETY: disp 有效，keycode 来自 X11 查询结果。
    let pressed = unsafe { (xtest.XTestFakeKeyEvent)(disp, code, X_PRESS, X_CURRENT_TIME) };
    // 按下失败时不再补发抬起：此时键位并未真正按下，补发反而会多出一个抬起事件。
    if pressed == 0 {
        return Err(format!("按键按下失败（keysym 0x{keysym:X}）"));
    }
    // SAFETY: 同上；无论按下结果如何都补发抬起，避免粘键。
    let released = unsafe { (xtest.XTestFakeKeyEvent)(disp, code, X_RELEASE, X_CURRENT_TIME) };
    // 抬起失败不会留下按下状态，但说明连接已异常，仍按失败上报。
    if released == 0 {
        return Err(format!("按键抬起失败（keysym 0x{keysym:X}）"));
    }
    Ok(())
}

/// 临时键盘映射守卫：离开作用域时写回备份并释放 X 服务器内存。
struct KeyboardMappingGuard<'a> {
    /// 已加载的 libX11 函数表。
    xlib: &'a Xlib,
    /// 打开的 X11 连接，生命周期覆盖守卫自身。
    disp: *mut Display,
    /// 被临时改写的键码。
    keycode: c_int,
    /// 每个键码对应的 keysym 数量（备份数组的长度依据）。
    keysyms_per_keycode: c_int,
    /// `XGetKeyboardMapping` 返回的原始映射，由本守卫负责 `XFree`。
    backup: *mut c_ulong,
}

impl Drop for KeyboardMappingGuard<'_> {
    fn drop(&mut self) {
        // 还原顺序固定：先写回备份映射，再 XSync 让服务器应用，最后释放备份内存。
        // 即使调用方提前 return / panic，这一步也保证布局不会被永久改坏。
        // SAFETY: backup 来自 XGetKeyboardMapping 且尚未释放；disp 仍然有效。
        unsafe {
            (self.xlib.XChangeKeyboardMapping)(
                self.disp,
                self.keycode,
                self.keysyms_per_keycode,
                self.backup,
                1,
            );
            (self.xlib.XSync)(self.disp, X_SYNC_DISCARD);
            (self.xlib.XFree)(self.backup.cast::<c_void>());
        }
    }
}

#[cfg(test)]
mod tests;
