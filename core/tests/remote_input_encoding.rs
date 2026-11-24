//! RDP 键鼠输入编码集成测试。
//!
//! 覆盖坐标换算、退化视口、三键配对、滚轮符号、扫描码顺序、长序列移动、
//! 闸门并发串行化与未知键跳过。断言只经公开 API，不复制被测实现的内部状态机。

use std::sync::Arc;

use ironrdp_pdu::input::MousePdu;
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::PointerFlags;
use smartlink_core::remote::input::{
    ABSOLUTE_COORD_MAX, InputGate, InputSource, MouseButton, RdpInputEncoder, RdpInputEvent,
    RdpMouseButton, RemoteInput, WHEEL_DELTA,
};

const VIEWPORT_WIDTH: u16 = 1920;
const VIEWPORT_HEIGHT: u16 = 1080;

/// 与实现同源的线性换算（MS-RDPBCGR 2.2.8.1.5）：像素 → 16 位绝对坐标。
/// 用同一公式算期望值，断言的是「边界与中点都按契约映射」，而不是抄死字面量。
fn scale_axis(pixel: u16, extent: u16) -> u16 {
    if extent <= 1 {
        return 0;
    }
    let numerator = u32::from(pixel) * ABSOLUTE_COORD_MAX;
    u16::try_from((numerator / u32::from(extent - 1)).min(ABSOLUTE_COORD_MAX)).unwrap_or(u16::MAX)
}

/// 取事件流里的普通鼠标 PDU；移动、按键、滚轮都走这个变体。
fn mouse_events(events: &[FastPathInputEvent]) -> Vec<&MousePdu> {
    events
        .iter()
        .filter_map(|event| match event {
            FastPathInputEvent::MouseEvent(pdu) => Some(pdu),
            _ => None,
        })
        .collect()
}

/// 取键盘事件 (flags, scancode)；Unicode 文本事件不在本文件的覆盖范围。
fn keyboard_events(events: &[FastPathInputEvent]) -> Vec<(KeyboardFlags, u8)> {
    events
        .iter()
        .filter_map(|event| match event {
            FastPathInputEvent::KeyboardEvent(flags, code) => Some((*flags, *code)),
            _ => None,
        })
        .collect()
}

#[test]
fn absolute_coordinates_map_across_viewport() {
    let mut encoder = RdpInputEncoder::new();
    encoder.set_viewport(VIEWPORT_WIDTH, VIEWPORT_HEIGHT);

    // 初始位置就是左上角 (0,0)，与 RDP 会话起始状态一致。
    let origin = encoder.mouse_position();
    assert_eq!((origin.x, origin.y), (0, 0), "初始鼠标应在原点");

    // 左上角与原点重合，会被去重成 0 条事件，但位置仍必须正确。
    assert!(encoder.encode(RemoteInput::MouseMove { x: 0, y: 0 }).is_empty());
    let origin = encoder.mouse_position();
    assert_eq!((origin.x, origin.y), (0, 0), "去重不能改变位置");

    // 中点两侧各取一格，验证线性映射和向下取整，而不是只测两端。
    for (x, y) in [(959_u16, 539_u16), (960, 540)] {
        let events = encoder.encode(RemoteInput::MouseMove { x, y });
        let pdu = mouse_events(&events)[0];
        assert_eq!(
            (pdu.x_position, pdu.y_position),
            (scale_axis(x, VIEWPORT_WIDTH), scale_axis(y, VIEWPORT_HEIGHT)),
            "({x},{y}) 的绝对坐标换算不符"
        );
        let position = encoder.mouse_position();
        assert_eq!(
            (position.x, position.y),
            (pdu.x_position, pdu.y_position),
            "内存态必须与发出的 PDU 一致"
        );
    }

    // 右下角必须落在 16 位绝对坐标上限，这一步同时覆盖越界夹取。
    let events = encoder.encode(RemoteInput::MouseMove { x: 1919, y: 1079 });
    let pdu = mouse_events(&events)[0];
    assert_eq!((pdu.x_position, pdu.y_position), (65535, 65535));
    assert_eq!(ABSOLUTE_COORD_MAX, u32::from(u16::MAX));
}

#[test]
fn zero_viewport_collapses_to_origin() {
    let mut encoder = RdpInputEncoder::new();

    // 宽高 <= 1 没有可映射区间，任意像素都回原点，且不能触发除零 panic。
    encoder.set_viewport(0, 0);
    encoder.encode(RemoteInput::MouseMove { x: 500, y: 400 });
    let position = encoder.mouse_position();
    assert_eq!((position.x, position.y), (0, 0), "0x0 视口的两个轴都应归零");

    encoder.set_viewport(1, 1);
    encoder.encode(RemoteInput::MouseMove { x: 12_345, y: 6_789 });
    let position = encoder.mouse_position();
    assert_eq!((position.x, position.y), (0, 0), "1x1 视口的两个轴都应归零");

    // 最大像素也不能让 extent - 1 下溢或把结果回绕。
    encoder.encode(RemoteInput::MouseMove { x: u16::MAX, y: u16::MAX });
    let position = encoder.mouse_position();
    assert_eq!((position.x, position.y), (0, 0), "边界像素仍应夹在原点");
}

#[test]
fn three_mouse_buttons_pair_down_and_up() {
    let mut encoder = RdpInputEncoder::new();
    let cases = [
        (MouseButton::Left, PointerFlags::LEFT_BUTTON),
        (MouseButton::Right, PointerFlags::RIGHT_BUTTON),
        (MouseButton::Middle, PointerFlags::MIDDLE_BUTTON_OR_WHEEL),
    ];

    let mut total = 0;
    for (button, flag) in cases {
        let down = encoder.encode(RemoteInput::MouseButton { button, pressed: true });
        let down_events = mouse_events(&down);
        assert_eq!(down_events.len(), 1, "{button:?} 按下应产生一条鼠标事件");
        assert!(down_events[0].flags.contains(flag), "{button:?} 按下必须带对应按钮位");
        assert!(down_events[0].flags.contains(PointerFlags::DOWN), "按下必须带 DOWN 位");

        let up = encoder.encode(RemoteInput::MouseButton { button, pressed: false });
        let up_events = mouse_events(&up);
        assert_eq!(up_events.len(), 1, "{button:?} 抬起应产生一条鼠标事件");
        assert!(up_events[0].flags.contains(flag), "{button:?} 抬起仍要标明是哪个键");
        assert!(!up_events[0].flags.contains(PointerFlags::DOWN), "抬起不得带 DOWN 位");

        total += down_events.len() + up_events.len();
    }
    assert_eq!(total, 6, "三键各按下一次、抬起一次，共 6 条鼠标事件");
}

#[test]
fn wheel_plus_minus_delta() {
    assert_eq!(WHEEL_DELTA, 120, "一格滚轮必须是 120 刻度");
    let mut encoder = RdpInputEncoder::new();

    let forward = encoder.encode(RemoteInput::Wheel { delta: WHEEL_DELTA });
    let forward = mouse_events(&forward);
    assert_eq!(forward.len(), 1, "正向滚轮应产生一条鼠标事件");
    assert!(forward[0].flags.contains(PointerFlags::VERTICAL_WHEEL));
    assert_eq!(forward[0].number_of_wheel_rotation_units, WHEEL_DELTA);

    let backward = encoder.encode(RemoteInput::Wheel { delta: -WHEEL_DELTA });
    let backward = mouse_events(&backward);
    assert_eq!(backward.len(), 1, "反向滚轮应产生一条鼠标事件");
    assert!(backward[0].flags.contains(PointerFlags::VERTICAL_WHEEL));
    // 方向位由编码层按数值符号补，内存态只保证数值带负号。
    assert_eq!(backward[0].number_of_wheel_rotation_units, -WHEEL_DELTA);
}

#[test]
fn eight_letter_scancodes_symmetric() {
    let mut encoder = RdpInputEncoder::new();
    // A..H 在 Set 1 里不是连续递增：B/C 落在 0x30/0x2E，必须按真实表断言。
    let expected = [
        ("KeyA", 0x1E_u8),
        ("KeyB", 0x30),
        ("KeyC", 0x2E),
        ("KeyD", 0x20),
        ("KeyE", 0x12),
        ("KeyF", 0x21),
        ("KeyG", 0x22),
        ("KeyH", 0x23),
    ];

    let mut batch = Vec::new();
    for (code, _) in expected {
        batch.push(RdpInputEvent::Key { code: code.to_owned(), pressed: true });
        batch.push(RdpInputEvent::Key { code: code.to_owned(), pressed: false });
    }
    let events = encoder.encode_events(&batch).unwrap_or_else(|error| panic!("{error}"));
    let keys = keyboard_events(&events);
    assert_eq!(keys.len(), 16, "八个键各按下+抬起，共 16 条键盘事件");

    for (index, (code, scancode)) in expected.iter().enumerate() {
        let down = keys[index * 2];
        let up = keys[index * 2 + 1];
        assert_eq!(down.1, *scancode, "{code} 的按下扫描码不符");
        assert_eq!(up.1, *scancode, "{code} 的抬起扫描码不符");
        assert!(!down.0.contains(KeyboardFlags::RELEASE), "{code} 按下不带 RELEASE");
        assert!(!down.0.contains(KeyboardFlags::EXTENDED), "{code} 不是扩展键");
        assert!(up.0.contains(KeyboardFlags::RELEASE), "{code} 抬起必须置 RELEASE 位");
    }
}

#[test]
fn hundred_moves_keep_last_position() {
    let mut encoder = RdpInputEncoder::new();
    encoder.set_viewport(VIEWPORT_WIDTH, VIEWPORT_HEIGHT);

    let mut emitted = 0;
    let mut last = (0_u16, 0_u16);
    for step in 0..100_u16 {
        // 坐标严格递增，避免被状态机去重；范围留在 1920x1080 内。
        let x = 100 + step * 10;
        let y = 50 + step * 7;
        emitted += encoder.encode(RemoteInput::MouseMove { x, y }).len();
        last = (x, y);
    }

    assert!(emitted > 0, "连续移动必须产生事件");
    let position = encoder.mouse_position();
    assert_eq!(
        (position.x, position.y),
        (scale_axis(last.0, VIEWPORT_WIDTH), scale_axis(last.1, VIEWPORT_HEIGHT)),
        "最后一次移动必须落在内存态"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_gate_serializes_writers() {
    let gate = Arc::new(InputGate::new());
    gate.set_viewport(VIEWPORT_WIDTH, VIEWPORT_HEIGHT).await;

    // 每个任务用独立按键，避免并发下的自动重复干扰「最终是否抬起」的判断。
    let codes = ["KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF"];
    let mut handles = Vec::new();
    for (index, code) in codes.iter().enumerate() {
        let gate = Arc::clone(&gate);
        let code = (*code).to_owned();
        let x = 100 + index as u16 * 60;
        let y = 100 + index as u16 * 40;
        handles.push(tokio::spawn(async move {
            gate.submit(InputSource::Human, RemoteInput::MouseMove { x, y }).await;
            gate.submit(
                InputSource::Ai,
                RemoteInput::MouseButton { button: MouseButton::Left, pressed: true },
            )
            .await;
            gate.submit(
                InputSource::Ai,
                RemoteInput::MouseButton { button: MouseButton::Left, pressed: false },
            )
            .await;
            gate.submit_events(
                InputSource::Human,
                &[
                    RdpInputEvent::Key { code: code.clone(), pressed: true },
                    RdpInputEvent::Key { code, pressed: false },
                ],
            )
            .await
            .unwrap_or_else(|error| panic!("并发批次不应失败：{error}"));
        }));
    }
    for handle in handles {
        handle.await.unwrap_or_else(|error| panic!("任务失败：{error}"));
    }

    // 再走一遍 wire 形状的鼠标键，确认 submit_events 与 submit 共用同一把锁。
    gate.submit_events(
        InputSource::Human,
        &[
            RdpInputEvent::MouseButton {
                button: RdpMouseButton::Right,
                pressed: true,
                x: 320,
                y: 240,
            },
            RdpInputEvent::MouseButton {
                button: RdpMouseButton::Right,
                pressed: false,
                x: 320,
                y: 240,
            },
        ],
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    // 最后一条确定性提交必须覆盖此前任意交错的鼠标位置。
    gate.submit(InputSource::Ai, RemoteInput::MouseMove { x: 640, y: 360 }).await;
    let position = gate.with_input(|encoder| encoder.mouse_position()).await;
    assert_eq!(
        (position.x, position.y),
        (scale_axis(640, VIEWPORT_WIDTH), scale_axis(360, VIEWPORT_HEIGHT)),
        "闸门释放后鼠标应停在最后一次提交的位置"
    );

    // 每个键都应由「按下 + 抬起」成对收尾；若某个键卡在按下，
    // ironrdp 会在再次按下时先补 RELEASE 再发按下，事件数就会超过 12。
    let mut replay = Vec::new();
    for code in codes {
        replay.push(RdpInputEvent::Key { code: code.to_owned(), pressed: true });
        replay.push(RdpInputEvent::Key { code: code.to_owned(), pressed: false });
    }
    let encoded = gate
        .submit_events(InputSource::Human, &replay)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(keyboard_events(&encoded).len(), 12, "所有键必须已抬起，重放才能是 12 条");
}

#[test]
fn unknown_key_is_skipped_per_event() {
    let mut encoder = RdpInputEncoder::new();
    encoder.set_viewport(VIEWPORT_WIDTH, VIEWPORT_HEIGHT);

    // 未知 code 只丢自己；同批的鼠标移动和后面的分号必须照常编码。
    let mixed = [
        RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true },
        RdpInputEvent::MouseMove { x: 5, y: 6 },
        RdpInputEvent::Key { code: "Semicolon".to_owned(), pressed: true },
    ];
    let events =
        encoder.encode_events(&mixed).unwrap_or_else(|error| panic!("混杂批次不应失败：{error}"));
    let keys = keyboard_events(&events);
    assert_eq!(keys.len(), 1, "未知键只丢自己，分号仍要编码");
    assert_eq!(keys[0].1, 0x27, "Semicolon 的 Set 1 扫描码是 0x27");
    let mice = mouse_events(&events);
    assert!(!mice.is_empty(), "同批鼠标移动必须保留");
    assert_eq!(
        (mice[0].x_position, mice[0].y_position),
        (scale_axis(5, VIEWPORT_WIDTH), scale_axis(6, VIEWPORT_HEIGHT))
    );

    // 整批都是未知 code 时没有任何可应用输入，必须保留错误路径。
    let unknown = [
        RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true },
        RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: false },
    ];
    let error = match encoder.encode_events(&unknown) {
        Err(error) => error,
        Ok(events) => panic!("整批未知键应报错，实际产生 {} 条事件", events.len()),
    };
    assert!(error.contains("不支持的键盘 code"), "错误串应说明不支持的 code：{error}");
    assert!(error.contains("KeyÅ"), "错误串应带上原始 code：{error}");
}
