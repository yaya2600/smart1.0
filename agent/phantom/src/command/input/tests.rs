//! `input` 的单元测试：纯换算逻辑 + 一条真 X11 注入往返。
//!
//! 前三组用例只验证坐标 / 按钮 / 滚轮的纯换算，不碰 X11；最后一组需要可用的
//! X 服务器（Xvfb 或真桌面），没有 `DISPLAY` 时自动跳过。

use std::time::{Duration, Instant};

use red_cell_common::input::{InputBatch, InputEvent};
use x11_dl::xlib::{ButtonPress, ButtonPressMask, ButtonReleaseMask, Window, XEvent, Xlib};

use super::*;

/// 等待 X 服务器投递按键事件的最长时间：Xvfb 上实测毫秒级，2 秒足够。
const BUTTON_EVENT_TIMEOUT: Duration = Duration::from_secs(2);

/// 轮询事件队列的间隔，避免忙等把测试线程占满。
const BUTTON_EVENT_POLL: Duration = Duration::from_millis(10);

/// 归一化坐标必须能落在屏幕首尾像素上，且中间值按比例缩放。
#[test]
fn normalized_coordinates_hit_screen_edges() {
    assert_eq!(normalized_to_pixel(0, 1080), 0);
    assert_eq!(normalized_to_pixel(INPUT_COORD_MAX, 1080), 1079);
    assert_eq!(normalized_to_pixel(32768, 1081), 540);
}

/// display 报告非法尺寸时退化为 0，不能 panic，也不能产出负坐标。
#[test]
fn normalized_coordinates_survive_bad_extent() {
    assert_eq!(normalized_to_pixel(0, 0), 0);
    assert_eq!(normalized_to_pixel(12345, -1), 0);
    assert_eq!(normalized_to_pixel(INPUT_COORD_MAX, 1), 0);
}

/// 五个按钮的协议编号 → X11 编号映射，左右键顺序相反是重点。
#[test]
fn mouse_buttons_follow_x11_numbering() {
    assert_eq!(x11_button(MouseButton::Left), 1);
    assert_eq!(x11_button(MouseButton::Right), 3);
    assert_eq!(x11_button(MouseButton::Middle), 2);
    assert_eq!(x11_button(MouseButton::X1), 8);
    assert_eq!(x11_button(MouseButton::X2), 9);
}

/// 滚轮增量换算：一格 120、不足一格仍算一格、超长滚动截到上限。
#[test]
fn wheel_steps_convert_and_clamp() {
    assert_eq!(wheel_steps(0), 0);
    assert_eq!(wheel_steps(INPUT_WHEEL_DELTA_UNIT), 1);
    assert_eq!(wheel_steps(-INPUT_WHEEL_DELTA_UNIT), 1);
    assert_eq!(wheel_steps(INPUT_WHEEL_DELTA_UNIT * 3), 3);
    assert_eq!(wheel_steps(-INPUT_WHEEL_DELTA_UNIT * 3), 3);
    assert_eq!(wheel_steps(i16::MAX), MAX_WHEEL_STEPS);
    assert_eq!(wheel_steps(i16::MIN), MAX_WHEEL_STEPS);
    assert_eq!(wheel_steps(60), 1);
    assert_eq!(wheel_steps(-60), 1);
}

/// 真实 X11 往返：XTest 注入的指针移动与按键必须被 X 服务器接收并投递回窗口。
///
/// 断言分两段：
/// 1. `XQueryPointer` 读服务器侧真实指针位置，必须等于 `normalized_to_pixel`
///    换算出的中心像素；
/// 2. 建一个全屏窗口选上 [`ButtonPressMask`]，注入左键按下后必须收到
///    `ButtonPress`，证明按键确实落到了目标窗口而不是被丢弃。
///
/// 只有设置了 `DISPLAY` 才执行；无桌面会话直接跳过，不把环境缺失算成失败。
/// 触发方式：`Xvfb :99 & DISPLAY=:99 cargo test -p phantom --lib input -- --test-threads=1`。
#[test]
fn inject_motion_and_click_round_trip_on_x11() {
    if std::env::var_os("DISPLAY").is_none() {
        eprintln!("跳过 X11 输入注入往返测试：未设置 DISPLAY");
        return;
    }

    // 与「无 DISPLAY」用例互斥：同一进程里不能一边删 DISPLAY 一边注入。
    let _lock =
        crate::command::tests::DISPLAY_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let xlib = Xlib::open().expect("加载 libX11");
    // SAFETY: 传空指针表示使用 DISPLAY 环境变量；句柄在函数末尾关闭，不跨线程。
    let disp = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
    assert!(!disp.is_null(), "XOpenDisplay 失败：DISPLAY 指向的 X 服务器不可用");

    // SAFETY: disp 非空，以下查询都只读 display 元数据。
    let (width, height) = unsafe {
        let screen = (xlib.XDefaultScreen)(disp);
        ((xlib.XDisplayWidth)(disp, screen), (xlib.XDisplayHeight)(disp, screen))
    };
    assert!(width > 0 && height > 0, "X 服务器报告了非法尺寸: {width}x{height}");
    let window_width = u32::try_from(width).expect("屏幕宽度必须能转成 u32");
    let window_height = u32::try_from(height).expect("屏幕高度必须能转成 u32");

    // 全屏窗口：Xvfb 没有窗口管理器，映射后立即位于最上层，指针落在屏内任意处
    // 都会被它接收，按键事件因此有确定落点。
    // SAFETY: disp 有效；窗口在函数末尾销毁。
    let (root, window) = unsafe {
        let root = (xlib.XDefaultRootWindow)(disp);
        let window =
            (xlib.XCreateSimpleWindow)(disp, root, 0, 0, window_width, window_height, 0, 0, 0);
        (root, window)
    };
    assert_ne!(window, 0, "XCreateSimpleWindow 失败");
    // SAFETY: disp / window 均有效；一次选齐按下与抬起，避免只收到一半事件。
    unsafe {
        (xlib.XSelectInput)(disp, window, ButtonPressMask | ButtonReleaseMask);
        (xlib.XMapWindow)(disp, window);
        (xlib.XSync)(disp, 0);
    }

    // 走生产路径注入，不另写一套 XTest 调用，保证测的就是 `CommandInput` 的行为。
    let center = InputEvent::mouse_move_absolute(32768, 32768).expect("构造绝对移动事件");
    inject_batch(&InputBatch::new(1, vec![center])).expect("注入鼠标绝对移动");

    // XQueryPointer 读的是服务器侧指针位置，等价于「移动事件确实生效」。
    let (mut root_return, mut child): (Window, Window) = (0, 0);
    let (mut root_x, mut root_y) = (0, 0);
    let (mut _win_x, mut _win_y) = (0, 0);
    let mut _mask = 0;
    // SAFETY: disp / root / window 有效；出参都是栈上可写对象。
    let queried = unsafe {
        (xlib.XQueryPointer)(
            disp,
            root,
            &mut root_return,
            &mut child,
            &mut root_x,
            &mut root_y,
            &mut _win_x,
            &mut _win_y,
            &mut _mask,
        )
    };

    inject_batch(&InputBatch::new(
        2,
        vec![InputEvent::MouseButton { button: MouseButton::Left, down: true }],
    ))
    .expect("注入鼠标左键按下");

    // 等 X 服务器把 ButtonPress 投递回来；期间可能夹着别的窗口事件，逐个排掉。
    let deadline = Instant::now() + BUTTON_EVENT_TIMEOUT;
    let mut press_seen = false;
    while !press_seen && Instant::now() < deadline {
        // SAFETY: disp 有效；XPending 只读事件队列长度。
        while unsafe { (xlib.XPending)(disp) } > 0 {
            // SAFETY: XEvent 是 C 联合体，全零是合法初值；XNextEvent 负责填实。
            let mut event: XEvent = unsafe { std::mem::zeroed() };
            // SAFETY: event 是栈上有效可写对象；disp 非空。
            unsafe { (xlib.XNextEvent)(disp, &mut event) };
            if event.get_type() == ButtonPress {
                // SAFETY: get_type() 已确认 union 活动成员是 button。
                let button = unsafe { event.button };
                if button.window == window && button.button == X_BUTTON_LEFT {
                    press_seen = true;
                }
            }
        }
        if !press_seen {
            std::thread::sleep(BUTTON_EVENT_POLL);
        }
    }

    // 无论断言结果如何都先补发抬起再拆窗口，避免 Xvfb 上留下按下的左键。
    inject_batch(&InputBatch::new(
        3,
        vec![InputEvent::MouseButton { button: MouseButton::Left, down: false }],
    ))
    .expect("注入鼠标左键抬起");

    // SAFETY: window 由本函数创建、disp 由本函数打开，销毁后不再使用。
    unsafe {
        (xlib.XDestroyWindow)(disp, window);
        (xlib.XCloseDisplay)(disp);
    }

    assert_ne!(queried, 0, "XQueryPointer 失败");
    assert_eq!(
        (root_x, root_y),
        (normalized_to_pixel(32768, width), normalized_to_pixel(32768, height)),
        "指针没有落到归一化中心坐标换算出的像素位置"
    );
    assert!(press_seen, "等待 {} ms 仍未收到 ButtonPress", BUTTON_EVENT_TIMEOUT.as_millis());
}
