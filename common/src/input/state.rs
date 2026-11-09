//! 输入状态跟踪与断线全释放。
//!
//! 2600 协议是**有状态**的：按下和抬起必须成对。连接断开、视频流停止或
//! 操作员主动释放时，需要把「当前还按着的键」全部补一条抬起事件，
//! 否则目标机会卡住 Ctrl、Shift 或鼠标左键。
//!
//! 本模块只维护集合和生成释放事件，不负责发送；调用方（master 或
//! teamserver）把 [`InputTracker::release_all`] 的结果编成 2600 批次即可。

use std::collections::BTreeSet;

use crate::input::codec::{InputEvent, MouseButton};

/// 当前按下的键盘键与鼠标键集合。
///
/// 使用 [`BTreeSet`] 而不是哈希集合，是为了让 [`InputTracker::release_all`]
/// 的输出顺序稳定（VK 码 / 鼠标键编号升序），便于单测断言和日志比对。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputTracker {
    /// 当前处于按下状态的 Windows 虚拟键码集合；VK 0 永远不会被加入。
    pressed_keys: BTreeSet<u16>,
    /// 当前处于按下状态的鼠标键集合。
    pressed_buttons: BTreeSet<MouseButton>,
}

impl InputTracker {
    /// 创建一个空的状态跟踪器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 根据一条输入事件更新按下集合。
    ///
    /// 只关心键盘与鼠标键的按下 / 抬起；指针移动、滚轮、文本不影响状态。
    /// VK 0 不是合法键码，直接忽略，避免污染全释放列表。
    pub fn observe(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Key { vk, down } => {
                if *vk == 0 {
                    return;
                }
                if *down {
                    self.pressed_keys.insert(*vk);
                } else {
                    self.pressed_keys.remove(vk);
                }
            }
            InputEvent::MouseButton { button, down } => {
                if *down {
                    self.pressed_buttons.insert(*button);
                } else {
                    self.pressed_buttons.remove(button);
                }
            }
            InputEvent::MouseMoveAbsolute { .. }
            | InputEvent::MouseMoveRelative { .. }
            | InputEvent::Wheel { .. }
            | InputEvent::Text { .. } => {}
        }
    }

    /// 指定 VK 当前是否处于按下状态。
    pub fn is_key_pressed(&self, vk: u16) -> bool {
        self.pressed_keys.contains(&vk)
    }

    /// 指定鼠标键当前是否处于按下状态。
    pub fn is_button_pressed(&self, button: MouseButton) -> bool {
        self.pressed_buttons.contains(&button)
    }

    /// 当前按下的键盘键数量。
    pub fn pressed_key_count(&self) -> usize {
        self.pressed_keys.len()
    }

    /// 当前按下的鼠标键数量。
    pub fn pressed_button_count(&self) -> usize {
        self.pressed_buttons.len()
    }

    /// 是否没有任何键处于按下状态。
    pub fn is_idle(&self) -> bool {
        self.pressed_keys.is_empty() && self.pressed_buttons.is_empty()
    }

    /// 生成「释放所有当前按下键 / 鼠标键」的事件列表。
    ///
    /// 顺序固定：先按 VK 升序补键盘抬起，再按鼠标键编号升序补鼠标抬起。
    /// 空状态返回空 `Vec`；调用方可以直接把结果交给
    /// [`crate::input::codec::encode`]（数量超过单批上限时需自行拆批）。
    pub fn release_all(&self) -> Vec<InputEvent> {
        let mut events = Vec::with_capacity(self.pressed_keys.len() + self.pressed_buttons.len());
        for vk in &self.pressed_keys {
            events.push(InputEvent::Key { vk: *vk, down: false });
        }
        for button in &self.pressed_buttons {
            events.push(InputEvent::MouseButton { button: *button, down: false });
        }
        events
    }

    /// 清空按下集合。
    ///
    /// 用于「已经发送全释放」之后重置本地状态，避免下一条连接重复补发。
    pub fn clear(&mut self) {
        self.pressed_keys.clear();
        self.pressed_buttons.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空跟踪器不产生任何释放事件。
    #[test]
    fn empty_tracker_releases_nothing() {
        let tracker = InputTracker::new();
        assert!(tracker.is_idle());
        assert_eq!(tracker.release_all(), Vec::new());
    }

    /// 按下后抬起会从集合中移除。
    #[test]
    fn key_up_removes_pressed_key() {
        let mut tracker = InputTracker::new();
        tracker.observe(&InputEvent::Key { vk: 0x41, down: true });
        assert!(tracker.is_key_pressed(0x41));
        tracker.observe(&InputEvent::Key { vk: 0x41, down: false });
        assert!(!tracker.is_key_pressed(0x41));
        assert!(tracker.is_idle());
    }

    /// 键盘、鼠标键都按下时，全释放按固定顺序补齐抬起。
    #[test]
    fn release_all_covers_keys_and_buttons_in_order() {
        let mut tracker = InputTracker::new();
        tracker.observe(&InputEvent::Key { vk: 0xA0, down: true });
        tracker.observe(&InputEvent::Key { vk: 0x41, down: true });
        tracker.observe(&InputEvent::MouseButton { button: MouseButton::X1, down: true });
        tracker.observe(&InputEvent::MouseButton { button: MouseButton::Left, down: true });
        assert_eq!(tracker.pressed_key_count(), 2);
        assert_eq!(tracker.pressed_button_count(), 2);

        let released = tracker.release_all();
        assert_eq!(
            released,
            vec![
                InputEvent::Key { vk: 0x41, down: false },
                InputEvent::Key { vk: 0xA0, down: false },
                InputEvent::MouseButton { button: MouseButton::Left, down: false },
                InputEvent::MouseButton { button: MouseButton::X1, down: false },
            ]
        );
    }

    /// 重复按下同一个键只记录一次，抬一次就清空。
    #[test]
    fn repeated_key_down_is_idempotent() {
        let mut tracker = InputTracker::new();
        let down = InputEvent::Key { vk: 0x41, down: true };
        tracker.observe(&down);
        tracker.observe(&down);
        assert_eq!(tracker.pressed_key_count(), 1);
        tracker.observe(&InputEvent::Key { vk: 0x41, down: false });
        assert!(tracker.is_idle());
    }

    /// VK 0 被忽略，不会进入全释放列表。
    #[test]
    fn zero_vk_is_ignored() {
        let mut tracker = InputTracker::new();
        tracker.observe(&InputEvent::Key { vk: 0, down: true });
        assert!(tracker.is_idle());
        assert_eq!(tracker.release_all(), Vec::new());
    }

    /// 指针移动、滚轮、文本不改变按下状态。
    #[test]
    fn non_button_events_do_not_change_state() {
        let mut tracker = InputTracker::new();
        tracker.observe(&InputEvent::mouse_move_absolute(1, 2).expect("坐标合法"));
        tracker.observe(&InputEvent::mouse_move_relative(1, 2).expect("位移合法"));
        tracker.observe(&InputEvent::Wheel { delta: 120 });
        tracker.observe(&InputEvent::text("你好").expect("文本合法"));
        assert!(tracker.is_idle());
    }

    /// clear 之后不再产生释放事件。
    #[test]
    fn clear_resets_state() {
        let mut tracker = InputTracker::new();
        tracker.observe(&InputEvent::Key { vk: 0x41, down: true });
        tracker.clear();
        assert!(tracker.is_idle());
        assert_eq!(tracker.release_all(), Vec::new());
    }
}
