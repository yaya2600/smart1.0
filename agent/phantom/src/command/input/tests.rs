//! `input` 的单元测试：只验证坐标 / 按钮 / 滚轮的纯换算，不碰 X11。

use super::*;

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
