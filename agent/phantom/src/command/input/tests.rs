//! `input` 的单元测试：纯换算 / uinput 编码 + 一条真 X11 注入往返。
//!
//! 前几组用例只验证坐标、按钮、滚轮、键码与会话判断的纯逻辑，不碰 X11，也不
//! 打开 `/dev/uinput`（编码结果只写内存 `Vec`）；倒数第二组需要可用的 X 服务器
//!（Xvfb 或真桌面），没有 `DISPLAY` 时自动跳过；最后一组是默认忽略的真机
//! `/dev/uinput` 冒烟，只在靶机上用 `--ignored` 手动跑。

use std::time::{Duration, Instant};

use red_cell_common::input::{InputBatch, InputEvent, VkKey};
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

/// uinput 字母键码必须按 Linux 物理 QWERTY 矩阵编号，而不是字母序。
///
/// 数值出处：内核头文件 `include/uapi/linux/input-event-codes.h`
///（`KEY_A = 30`、`KEY_B = 48`、`KEY_Q = 16`、`KEY_Z = 44`）。
#[test]
fn uinput_keycodes_follow_physical_qwerty() {
    assert_eq!(uinput::vk_to_keycode(VkKey::A), Some(30));
    assert_eq!(uinput::vk_to_keycode(VkKey::B), Some(48));
    assert_eq!(uinput::vk_to_keycode(VkKey::Q), Some(16));
    assert_eq!(uinput::vk_to_keycode(VkKey::Z), Some(44));
    // A 与 Z 只差 14，说明不是 ASCII 顺序（ASCII 里 A=65、Z=90）。
    assert_eq!(
        uinput::vk_to_keycode(VkKey::A).map(|a| uinput::vk_to_keycode(VkKey::Z).map(|z| z - a)),
        Some(Some(14))
    );
}

/// 协议里出现的每个逻辑键都必须有 uinput 键码。
///
/// 唯一允许重码的是三对「通用修饰键 / 左修饰键」别名：`Shift` 与
/// `LeftShift` 物理上就是同一个键，映射到同一个 keycode 属于设计而不是错误。
#[test]
fn every_vk_key_has_uinput_keycode() {
    for key in VkKey::ALL {
        assert!(uinput::vk_to_keycode(*key).is_some(), "逻辑键 {key:?} 缺少 uinput 键码");
    }

    // 三对别名先钉死，后面才能断言「其余键码两两不同」。
    for (generic, left) in [
        (VkKey::Shift, VkKey::LeftShift),
        (VkKey::Control, VkKey::LeftControl),
        (VkKey::Alt, VkKey::LeftAlt),
    ] {
        let generic_code = uinput::vk_to_keycode(generic).expect("通用修饰键缺少键码");
        let left_code = uinput::vk_to_keycode(left).expect("左修饰键缺少键码");
        assert_eq!(generic_code, left_code, "{generic:?} 与 {left:?} 应落到同一个物理键");
    }

    // 去掉三个通用别名后，其余键码必须两两不同，防止复制粘贴写错常量。
    let mut codes = Vec::with_capacity(VkKey::ALL.len());
    for key in VkKey::ALL {
        if matches!(*key, VkKey::Shift | VkKey::Control | VkKey::Alt) {
            continue;
        }
        codes.push(uinput::vk_to_keycode(*key).expect("逻辑键缺少 uinput 键码"));
    }
    let total = codes.len();
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), total, "除三对修饰键别名外，存在两个逻辑键映射到同一个键码");
}

/// 按给定环境变量表计算会话类型。
fn session_type_with(vars: &[(&str, &str)]) -> &'static str {
    session_type_from(|key| {
        vars.iter().find(|(name, _)| *name == key).map(|(_, value)| (*value).to_string())
    })
}

/// 会话类型只用于日志：`XDG_SESSION_TYPE` 优先，缺失时才看 Wayland / X11 变量。
#[test]
fn session_type_prefers_xdg_then_display_variables() {
    assert_eq!(session_type_with(&[("XDG_SESSION_TYPE", "wayland")]), SESSION_WAYLAND);
    assert_eq!(session_type_with(&[("XDG_SESSION_TYPE", "x11")]), SESSION_X11);
    // 已知但不认识的值不回退到 DISPLAY：显式声明过就以它为准。
    assert_eq!(
        session_type_with(&[("XDG_SESSION_TYPE", "tty"), ("DISPLAY", ":0")]),
        SESSION_UNKNOWN
    );
    assert_eq!(session_type_with(&[("WAYLAND_DISPLAY", "wayland-0")]), SESSION_WAYLAND);
    assert_eq!(session_type_with(&[("DISPLAY", ":99")]), SESSION_X11);
    // 空值等同于未设置。
    assert_eq!(session_type_with(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", "")]), SESSION_UNKNOWN);
    assert_eq!(session_type_with(&[]), SESSION_UNKNOWN);
}

/// ASCII 文本映射：大小写共用键码、Shift 决定大小写，数字行符号带 Shift。
#[test]
fn ascii_text_maps_to_keycodes_and_shift() {
    let letter_a = uinput::vk_to_keycode(VkKey::A);
    assert_eq!(uinput::char_to_keycode('a'), letter_a.map(|code| (code, false)));
    assert_eq!(uinput::char_to_keycode('A'), letter_a.map(|code| (code, true)));

    let digit_one = uinput::char_to_keycode('1').expect("数字 1 必须可映射");
    assert!(!digit_one.1);
    // '!' 与 '1' 共用同一个物理键，只差 Shift。
    assert_eq!(uinput::char_to_keycode('!'), Some((digit_one.0, true)));

    // 空格 / 回车 / 制表符与对应逻辑键使用同一个键码。
    assert_eq!(
        uinput::char_to_keycode(' ').map(|(code, _)| code),
        uinput::vk_to_keycode(VkKey::Space)
    );
    assert_eq!(
        uinput::char_to_keycode('\n').map(|(code, _)| code),
        uinput::vk_to_keycode(VkKey::Enter)
    );
    assert_eq!(
        uinput::char_to_keycode('\t').map(|(code, _)| code),
        uinput::vk_to_keycode(VkKey::Tab)
    );
}

/// 文本编码顺序：普通字符「按下 → 抬起 → 同步」，大写字母与符号在两侧多夹一
/// 次左 Shift。
#[test]
fn encode_text_emits_press_release_and_sync() {
    let mut events = Vec::new();
    uinput::encode_text("aB!", &mut events).expect("ASCII 文本必须能编码");

    let key_a = uinput::vk_to_keycode(VkKey::A).expect("A 有键码");
    let key_shift = uinput::vk_to_keycode(VkKey::LeftShift).expect("左 Shift 有键码");

    // 'a' 3 条；'B'（Shift + 按键 + 同步）5 条；'!' 同样 5 条。
    assert_eq!(events.len(), 13);
    assert_eq!((events[0].type_, events[0].code, events[0].value), (uinput::EV_KEY, key_a, 1));
    assert_eq!((events[1].type_, events[1].code, events[1].value), (uinput::EV_KEY, key_a, 0));
    assert_eq!(events[2].type_, uinput::EV_SYN);

    assert_eq!((events[3].type_, events[3].code, events[3].value), (uinput::EV_KEY, key_shift, 1));
    assert_eq!(events[4].type_, uinput::EV_KEY);
    assert_eq!(events[5].value, 0);
    assert_eq!((events[6].type_, events[6].code, events[6].value), (uinput::EV_KEY, key_shift, 0));
    assert_eq!(events[7].type_, uinput::EV_SYN);
}

/// 非 ASCII 文本直接报错，不能静默丢弃，也不能留下半截事件。
#[test]
fn non_ascii_text_is_rejected() {
    assert!(uinput::char_to_keycode('中').is_none());

    let mut events = Vec::new();
    let error = uinput::encode_text("你好", &mut events).expect_err("非 ASCII 必须报错");
    assert!(error.contains("非 ASCII"), "错误文案应指明非 ASCII: {error}");
    assert!(events.is_empty(), "报错时不能留下半截事件");
}

/// 绝对坐标直接透传 0..=65535；滚轮保留方向；鼠标键落到 `BTN_*`。
///
/// 协议值与内核事件一一对应，不做额外缩放。
#[test]
fn encode_batch_passes_protocol_values_through() {
    let batch = InputBatch::new(
        1,
        vec![
            InputEvent::mouse_move_absolute(0, u32::from(INPUT_COORD_MAX))
                .expect("构造绝对移动事件"),
            InputEvent::Wheel { delta: INPUT_WHEEL_DELTA_UNIT },
            InputEvent::MouseButton { button: MouseButton::Left, down: true },
        ],
    );
    let mut events = Vec::new();
    uinput::encode_batch(&batch, &mut events).expect("整批事件必须能编码");

    // 绝对移动 2 条轴事件 + 滚轮 1 条 + 按键 1 条 = 4 条数据事件；
    // 每个逻辑事件各追一条 SYN_REPORT，合计 7 条。
    assert_eq!(events.len(), 7);
    assert_eq!(
        (events[0].type_, events[0].code, events[0].value),
        (uinput::EV_ABS, uinput::ABS_X, 0)
    );
    assert_eq!(
        (events[1].type_, events[1].code, events[1].value),
        (uinput::EV_ABS, uinput::ABS_Y, i32::from(INPUT_COORD_MAX))
    );
    assert_eq!(events[2].type_, uinput::EV_SYN);
    assert_eq!(
        (events[3].type_, events[3].code, events[3].value),
        (uinput::EV_REL, uinput::REL_WHEEL, 1)
    );
    assert_eq!(events[4].type_, uinput::EV_SYN);
    assert_eq!(
        (events[5].type_, events[5].code, events[5].value),
        (uinput::EV_KEY, uinput::BTN_LEFT, 1)
    );
    assert_eq!(events[6].type_, uinput::EV_SYN);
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

/// 真机 uinput 冒烟：真的创建 `/dev/uinput` 虚拟设备并注入「A 按下 / 抬起」。
///
/// 默认 `#[ignore]`，因为需要 `/dev/uinput` 写权限（root 或 `input` 组）。
/// 靶机上这样跑：
///
/// ```text
/// ./phantom-<hash> --ignored --test-threads=1 live_uinput_injects_key_events
/// ```
///
/// 想用 `evtest` 看到内核事件时，加环境变量 `PHANTOM_UINPUT_HOLD_SECS=6`：
/// 第一轮注入后设备保持存活 6 秒，期间另开终端 `evtest` 选中 `phantom-remote`，
/// 随后第二轮注入的 `KEY_A` 按下 / 抬起会显示在 evtest 里。之所以要两轮，是因为
/// evdev 只把「客户端打开之后」产生的事件投递给它，先挂载再注入才看得到。
#[test]
#[ignore = "需要 /dev/uinput 写权限，默认不跑"]
fn live_uinput_injects_key_events() {
    // 每轮都是同一个物理动作，抽成闭包避免两处写两遍；seq 只是协议侧序号。
    let press_and_release = |seq| {
        InputBatch::new(
            seq,
            vec![
                InputEvent::Key { vk: VkKey::A.as_vk(), down: true },
                InputEvent::Key { vk: VkKey::A.as_vk(), down: false },
            ],
        )
    };

    // 第一轮：创建设备并写入一次，确认 ioctl 与 write 都成功。
    uinput::inject_batch(&press_and_release(1))
        .expect("uinput 注入失败：确认 /dev/uinput 可写（root 或 input 组）");

    // 可选保持窗口：给外部 evtest / `libinput debug-events` 留挂载时间。
    if let Ok(raw) = std::env::var("PHANTOM_UINPUT_HOLD_SECS") {
        let secs: u64 = raw.parse().expect("PHANTOM_UINPUT_HOLD_SECS 必须是整数秒");
        eprintln!("phantom-remote 已创建并保持 {secs} 秒，供 evtest 挂载");
        std::thread::sleep(Duration::from_secs(secs));
        uinput::inject_batch(&press_and_release(2)).expect("第二轮 uinput 注入失败");
    }
}

/// 生产调度层兜底：`DISPLAY` 未设置时 XTest 必然失败，`inject_batch` 必须自动回落到
/// `/dev/uinput`，而不是把错误抛给调用方。这条用例走的是 `CommandInput` 真正使用的
/// 调度函数（先 XTest、失败再 uinput），不是 uinput 内部实现，因此能证明纯 Wayland
/// 会话下 2600 仍然可用。运行方式：靶机上 `env -u DISPLAY` 后加 `--ignored` 跑。
#[test]
#[ignore = "需要 /dev/uinput 写权限；会临时把 DISPLAY 指向不存在的编号"]
fn live_fallback_without_x11_still_injects() {
    // 一个绝不会存在的 display 编号：连上去只会得到 XOpenDisplay 失败，等价于
    // 「机器上没有 X 服务器」的纯 Wayland 场景。
    //
    // 为什么不能只靠 `env -u DISPLAY`：`display_candidates()` 在 `DISPLAY` 缺失时
    // 会回退探测 `:0` / `:99` / `:1`，靶机上常驻的 Xvfb 正好在 `:99`，XTest 会意外
    // 成功，兜底分支永远走不到（本轮实测就是栽在这里）。显式给一个死编号，才能
    // 保证 XTest 一定失败。
    const DEAD_DISPLAY: &str = ":4295";

    let saved_display = std::env::var("DISPLAY").ok();
    // SAFETY: 本测试默认 ignore，靶机以 `--test-threads=1` 单线程运行，此刻进程内
    // 没有其他线程读写环境变量；测试结束（或进程退出）即恢复。
    unsafe { std::env::set_var("DISPLAY", DEAD_DISPLAY) };

    // 与上一条冒烟同构：每轮只按一次 A 再抬起，seq 仅作协议侧序号。
    let press_and_release = |seq| {
        InputBatch::new(
            seq,
            vec![
                InputEvent::Key { vk: VkKey::A.as_vk(), down: true },
                InputEvent::Key { vk: VkKey::A.as_vk(), down: false },
            ],
        )
    };

    // 断言点：XTest 拿到死 display 必定失败，函数内部应吞掉该错误改走 uinput。
    let first = inject_batch(&press_and_release(1));
    // 先把环境复原再断言，避免断言 panic 时把死 DISPLAY 留给后续用例（同进程）。
    // SAFETY: 同上，单线程。
    unsafe {
        match &saved_display {
            Some(value) => std::env::set_var("DISPLAY", value),
            None => std::env::remove_var("DISPLAY"),
        }
    }
    first.expect("XTest 不可用时应回落到 uinput 并注入成功：确认 /dev/uinput 可写");

    // 可选保持窗口，语义同 live_uinput_injects_key_events。
    if let Ok(raw) = std::env::var("PHANTOM_UINPUT_HOLD_SECS") {
        let secs: u64 = raw.parse().expect("PHANTOM_UINPUT_HOLD_SECS 必须是整数秒");
        eprintln!("phantom-remote（兜底路径）已创建并保持 {secs} 秒，供 evtest 挂载");
        std::thread::sleep(Duration::from_secs(secs));
        // 第二轮同样要压到死 display 上，才能继续验证兜底而不是走 XTest。
        // SAFETY: 同上，单线程。
        unsafe { std::env::set_var("DISPLAY", DEAD_DISPLAY) };
        let second = inject_batch(&press_and_release(2));
        // SAFETY: 同上，单线程。
        unsafe {
            match &saved_display {
                Some(value) => std::env::set_var("DISPLAY", value),
                None => std::env::remove_var("DISPLAY"),
            }
        }
        second.expect("第二轮兜底注入失败");
    }
}
