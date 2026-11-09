//! 输入事件合批：窗口、去重与超限截断。
//!
//! 设计依据：`docs/PLAN-SMARTLINK-V1.md` §5——指针移动合并到 ≤60 Hz
//! （约 16 ms 一批），键盘等离散事件立刻发送，单批最多 32 条。
//!
//! 本模块不读时钟：调用方把当前毫秒数传给 [`InputBatcher::push`] 和
//! [`InputBatcher::should_flush`]，这样合批规则可以完全用单测覆盖，
//! master 侧无论用哪个事件循环都不需要改这里的代码。
//!
//! 截断原则：**任何情况下都不丢「抬起 / 释放」事件**。丢一个 key-up 会让
//! 目标机一直按着那个键，这是远程桌面里最典型的事故；因此超限时优先丢
//! 最早的指针移动，其次丢最早的按下类事件。

use crate::input::codec::{INPUT_BATCH_MAX_EVENTS, InputBatch, InputEvent};
use crate::input::error::InputError;

/// 允许的最小合批窗口，单位毫秒。
///
/// 出处：`docs/PLAN-SMARTLINK-V1.md` §5 规定合批窗口为 8～16 ms。
pub const INPUT_COALESCE_MIN_MS: u64 = 8;

/// 允许的最大合批窗口，单位毫秒。
///
/// 16 ms 对应约 62.5 Hz，正好覆盖 60 Hz 屏幕的指针采样，再大就会让
/// 指针拖动出现肉眼可见的阶梯感。
pub const INPUT_COALESCE_MAX_MS: u64 = 16;

/// 默认合批窗口，单位毫秒。
///
/// 取上限 16 ms：在协议允许范围内尽量少发包，指针仍然接近 60 Hz。
pub const INPUT_COALESCE_DEFAULT_MS: u64 = INPUT_COALESCE_MAX_MS;

/// 判断两条事件是否是「同一按键、同一方向」。
///
/// 只有键码（或鼠标键）与按下位都相同才视为重复；按下与抬起方向不同，
/// 永远不会被折叠，保证一次点击的按下 / 抬起成对保留。
fn is_same_key_and_direction(previous: &InputEvent, current: &InputEvent) -> bool {
    match (previous, current) {
        (
            InputEvent::Key { vk: previous_vk, down: previous_down },
            InputEvent::Key { vk: current_vk, down: current_down },
        ) => previous_vk == current_vk && previous_down == current_down,
        (
            InputEvent::MouseButton { button: previous_button, down: previous_down },
            InputEvent::MouseButton { button: current_button, down: current_down },
        ) => previous_button == current_button && previous_down == current_down,
        _ => false,
    }
}

/// 对一批事件做窗口内去重。
///
/// 规则：
/// 1. **连续**的同一按键、同一方向重复事件只保留一条（例如按住不放产生的
///    自动重复 key-down）。只折叠相邻项，避免把「按下 → 抬起 → 再按下」
///    这种快速连击压成一条。
/// 2. 一段连续的指针移动如果全是绝对移动，只保留最后一条——绝对坐标是
///    覆盖语义，旧位置没有保留价值；期间若夹着点击等离散事件，则不会被
///    跨过折叠，避免点击落错位置。
/// 3. 相对移动是增量语义，不能只保留最后一条，按原样保留。
/// 4. 其它事件（滚轮、文本、按键）保持原顺序。
pub fn coalesce(events: &[InputEvent]) -> Vec<InputEvent> {
    let mut output = Vec::with_capacity(events.len());
    let mut index = 0usize;

    while index < events.len() {
        // 先处理整段连续的指针移动，段内可以安全地做覆盖式折叠。
        if events[index].is_pointer_move() {
            let run_start = index;
            while index < events.len() && events[index].is_pointer_move() {
                index += 1;
            }
            let run = &events[run_start..index];
            let all_absolute =
                run.iter().all(|event| matches!(event, InputEvent::MouseMoveAbsolute { .. }));
            if all_absolute {
                // 全部是绝对移动：只保留该段最后一个位置。
                if let Some(last) = run.last() {
                    output.push(last.clone());
                }
            } else {
                // 含相对移动：增量不能合并，整段保留。
                output.extend(run.iter().cloned());
            }
            continue;
        }

        let event = &events[index];
        // 相邻重复：丢弃后出现的那条，保持第一次按下 / 抬起的位置。
        // 用 is_some_and 而不是嵌套 if，避免 clippy::collapsible_if 告警。
        if output.last().is_some_and(|previous| is_same_key_and_direction(previous, event)) {
            index += 1;
            continue;
        }
        output.push(event.clone());
        index += 1;
    }

    output
}

/// 校验单批事件上限是否落在协议允许区间。
fn validate_max_events(max_events: usize) -> Result<(), InputError> {
    if max_events == 0 || max_events > INPUT_BATCH_MAX_EVENTS {
        return Err(InputError::EventLimitOutOfRange {
            max_events,
            hard_max: INPUT_BATCH_MAX_EVENTS,
        });
    }
    Ok(())
}

/// 把事件列表截断到 `max_events` 条以内。
///
/// 截断顺序：
/// 1. 反复丢弃**最早**的指针移动，直到不超限；
/// 2. 仍然超限时，反复丢弃**最早**的非释放事件（按下、滚轮、文本）；
/// 3. 如果剩下的全是释放事件且仍超限，说明调用方积压了超过协议上限的
///    按键抬起，无法在不丢释放的前提下装进一批，返回
///    [`InputError::TooManyEvents`]，由调用方拆成多批发送。
///
/// 该函数是纯函数，输入顺序不变的部分保持原有相对顺序。
pub fn limit_events(
    mut events: Vec<InputEvent>,
    max_events: usize,
) -> Result<Vec<InputEvent>, InputError> {
    validate_max_events(max_events)?;

    // 第一优先级：指针移动最不关键，先丢最早的移动。
    while events.len() > max_events {
        match events.iter().position(InputEvent::is_pointer_move) {
            Some(position) => {
                events.remove(position);
            }
            None => break,
        }
    }

    // 第二优先级：丢最早的按下类事件，但绝不丢释放事件。
    while events.len() > max_events {
        match events.iter().position(|event| !event.is_release()) {
            Some(position) => {
                events.remove(position);
            }
            None => {
                return Err(InputError::TooManyEvents { count: events.len(), max: max_events });
            }
        }
    }

    Ok(events)
}

/// 输入合批器。
///
/// 生命周期：第一次 [`InputBatcher::push`] 记录窗口起点；调用方按
/// [`InputBatcher::should_flush`] 的返回值决定何时 [`InputBatcher::take`] /
/// [`InputBatcher::flush`]。窗口到期或队内出现离散事件（键盘、鼠标键、
/// 滚轮、文本）都会让 `should_flush` 返回 `true`。
#[derive(Debug, Clone)]
pub struct InputBatcher {
    /// 合批窗口，单位毫秒；构造时限定在 8～16 ms。
    window_ms: u64,
    /// 单批事件上限，构造时限定在 1～32 条。
    max_events: usize,
    /// 当前窗口内尚未发送的事件，保持采集顺序。
    pending: Vec<InputEvent>,
    /// 当前窗口的起始时刻（调用方时钟，单位毫秒）；空队列时为 `None`。
    window_started_ms: Option<u64>,
}

impl InputBatcher {
    /// 创建一个合批器。
    ///
    /// `window_ms` 必须在 [`INPUT_COALESCE_MIN_MS`]..=[`INPUT_COALESCE_MAX_MS`]
    /// 之间；`max_events` 必须在 1..=[`INPUT_BATCH_MAX_EVENTS`] 之间。
    /// 越界返回 [`InputError::WindowOutOfRange`] 或
    /// [`InputError::EventLimitOutOfRange`]，不做静默夹取。
    pub fn new(window_ms: u64, max_events: usize) -> Result<Self, InputError> {
        if !(INPUT_COALESCE_MIN_MS..=INPUT_COALESCE_MAX_MS).contains(&window_ms) {
            return Err(InputError::WindowOutOfRange {
                window_ms,
                min: INPUT_COALESCE_MIN_MS,
                max: INPUT_COALESCE_MAX_MS,
            });
        }
        validate_max_events(max_events)?;
        Ok(Self { window_ms, max_events, pending: Vec::new(), window_started_ms: None })
    }

    /// 用协议推荐参数创建合批器：16 ms 窗口、32 条上限。
    pub fn with_defaults() -> Self {
        Self {
            window_ms: INPUT_COALESCE_DEFAULT_MS,
            max_events: INPUT_BATCH_MAX_EVENTS,
            pending: Vec::new(),
            window_started_ms: None,
        }
    }

    /// 返回合批窗口长度，单位毫秒。
    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    /// 返回单批事件上限。
    pub fn max_events(&self) -> usize {
        self.max_events
    }

    /// 当前窗口是否还没有任何事件。
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// 当前窗口已缓存的事件数（未去重、未截断）。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// 追加一条事件，并记录窗口起点。
    ///
    /// `now_ms` 是调用方单调时钟的毫秒值；只在队列为空时用于记录窗口起点，
    /// 因此同一窗口内多次 push 不会把窗口不断向后推。
    pub fn push(&mut self, event: InputEvent, now_ms: u64) {
        if self.window_started_ms.is_none() {
            self.window_started_ms = Some(now_ms);
        }
        self.pending.push(event);
    }

    /// 返回现在是否应该发送当前窗口。
    ///
    /// - 队列为空：返回 `false`；
    /// - 队内出现任一离散事件（非指针移动）：立即返回 `true`，对应文档中
    ///   「键盘事件立刻发」的要求；
    /// - 只有指针移动：从窗口起点起算满 `window_ms` 才返回 `true`。
    pub fn should_flush(&self, now_ms: u64) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        if self.pending.iter().any(|event| !event.is_pointer_move()) {
            return true;
        }
        match self.window_started_ms {
            Some(started) => now_ms.saturating_sub(started) >= self.window_ms,
            None => false,
        }
    }

    /// 取出当前窗口的事件并清空队列。
    ///
    /// 返回前依次执行 [`coalesce`] 与 [`limit_events`]；空队列返回空 `Vec`。
    /// 若截断阶段发现「只剩释放事件仍超限」，返回
    /// [`InputError::TooManyEvents`] 且**不清空**队列，调用方可拆分成多批
    /// 后再次取。
    pub fn take(&mut self) -> Result<Vec<InputEvent>, InputError> {
        let coalesced = coalesce(&self.pending);
        let limited = limit_events(coalesced, self.max_events)?;
        self.pending.clear();
        self.window_started_ms = None;
        Ok(limited)
    }

    /// 取出当前窗口并包装成 [`InputBatch`]。
    ///
    /// 空队列返回 `Ok(None)`；`seq` 由调用方分配，原样写入批次头。
    pub fn flush(&mut self, seq: u32) -> Result<Option<InputBatch>, InputError> {
        let events = self.take()?;
        if events.is_empty() { Ok(None) } else { Ok(Some(InputBatch::new(seq, events))) }
    }
}

impl Default for InputBatcher {
    fn default() -> Self {
        Self::with_defaults()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::codec::MouseButton;

    /// 构造一个键盘按下事件，供测试复用。
    fn key_down(vk: u16) -> InputEvent {
        InputEvent::Key { vk, down: true }
    }

    /// 构造一个键盘抬起事件，供测试复用。
    fn key_up(vk: u16) -> InputEvent {
        InputEvent::Key { vk, down: false }
    }

    /// 默认合批器参数符合协议：16 ms 窗口、32 条上限。
    #[test]
    fn default_batcher_uses_protocol_parameters() {
        let batcher = InputBatcher::with_defaults();
        assert_eq!(batcher.window_ms(), 16);
        assert_eq!(batcher.max_events(), 32);
        assert!(batcher.is_empty());
    }

    /// 窗口越界与事件上限越界都拒绝。
    #[test]
    fn constructor_rejects_out_of_range_parameters() {
        assert!(matches!(
            InputBatcher::new(7, 32),
            Err(InputError::WindowOutOfRange { window_ms: 7, .. })
        ));
        assert!(matches!(
            InputBatcher::new(17, 32),
            Err(InputError::WindowOutOfRange { window_ms: 17, .. })
        ));
        assert!(matches!(
            InputBatcher::new(8, 0),
            Err(InputError::EventLimitOutOfRange { max_events: 0, .. })
        ));
        assert!(matches!(
            InputBatcher::new(16, 33),
            Err(InputError::EventLimitOutOfRange { max_events: 33, .. })
        ));
    }

    /// 相邻的重复 key-down 折叠为一条。
    #[test]
    fn repeated_key_down_is_folded() {
        let events = vec![key_down(0x41), key_down(0x41), key_down(0x41)];
        assert_eq!(coalesce(&events), vec![key_down(0x41)]);
    }

    /// 按下与抬起方向不同，绝不能被折叠。
    #[test]
    fn key_down_and_key_up_are_both_kept() {
        let events = vec![key_down(0x41), key_up(0x41)];
        assert_eq!(coalesce(&events), events);
    }

    /// 快速连击（按下 → 抬起 → 按下）不能被压成一条。
    #[test]
    fn rapid_double_press_is_preserved() {
        let events = vec![key_down(0x41), key_up(0x41), key_down(0x41)];
        assert_eq!(coalesce(&events), events);
    }

    /// 连续绝对移动只保留最后一条。
    #[test]
    fn consecutive_absolute_moves_keep_last() {
        let first = InputEvent::mouse_move_absolute(10, 10).expect("坐标合法");
        let second = InputEvent::mouse_move_absolute(20, 20).expect("坐标合法");
        let third = InputEvent::mouse_move_absolute(30, 30).expect("坐标合法");
        let events = vec![first, second, third.clone()];
        assert_eq!(coalesce(&events), vec![third]);
    }

    /// 两次移动之间夹一次点击时，不能跨过点击折叠移动。
    #[test]
    fn click_between_moves_blocks_folding() {
        let before = InputEvent::mouse_move_absolute(10, 10).expect("坐标合法");
        let click = InputEvent::MouseButton { button: MouseButton::Left, down: true };
        let after = InputEvent::mouse_move_absolute(30, 30).expect("坐标合法");
        let events = vec![before, click, after];
        assert_eq!(coalesce(&events), events);
    }

    /// 相对移动是增量，连续多条都要保留。
    #[test]
    fn relative_moves_are_not_collapsed() {
        let first = InputEvent::mouse_move_relative(1, 0).expect("位移合法");
        let second = InputEvent::mouse_move_relative(2, 0).expect("位移合法");
        let events = vec![first, second];
        assert_eq!(coalesce(&events), events);
    }

    /// 超限时先丢最早的指针移动，按键事件不受影响。
    #[test]
    fn limit_drops_pointer_move_before_key_events() {
        let move_event = InputEvent::mouse_move_absolute(1, 1).expect("坐标合法");
        let events = vec![move_event, key_down(0x41), key_up(0x41)];
        let limited = limit_events(events, 2).expect("上限合法");
        assert_eq!(limited, vec![key_down(0x41), key_up(0x41)]);
    }

    /// 超限时绝不丢释放事件：33 条里最后一条是抬起，截断后仍保留。
    #[test]
    fn limit_never_drops_release_event() {
        let mut events: Vec<InputEvent> = (1..=32u16).map(key_down).collect();
        events.push(key_up(0x41));
        let limited = limit_events(events, 32).expect("上限合法");
        assert_eq!(limited.len(), 32);
        let last = limited.last().expect("非空");
        assert!(last.is_release());
        assert_eq!(last, &key_up(0x41));
    }

    /// 全部是释放事件且超过上限时，返回错误让调用方拆批。
    #[test]
    fn all_releases_over_limit_is_an_error() {
        let events: Vec<InputEvent> = (1..=33u16).map(key_up).collect();
        assert!(matches!(
            limit_events(events, 32),
            Err(InputError::TooManyEvents { count: 33, max: 32 })
        ));
    }

    /// 离散事件进入队列后应立即发送。
    #[test]
    fn discrete_event_requests_immediate_flush() {
        let mut batcher = InputBatcher::new(16, 32).expect("参数合法");
        assert!(!batcher.should_flush(0));
        batcher.push(key_down(0x41), 0);
        assert!(batcher.should_flush(0));
    }

    /// 只有指针移动时，必须等窗口到期才发送。
    #[test]
    fn pointer_move_waits_for_window() {
        let mut batcher = InputBatcher::new(8, 32).expect("参数合法");
        batcher.push(InputEvent::mouse_move_absolute(1, 1).expect("坐标合法"), 100);
        assert!(!batcher.should_flush(107));
        assert!(batcher.should_flush(108));
    }

    /// flush 会去重、包装成批次并清空队列。
    #[test]
    fn flush_wraps_batch_and_clears_pending() {
        let mut batcher = InputBatcher::new(16, 32).expect("参数合法");
        batcher.push(key_down(0x41), 0);
        batcher.push(key_down(0x41), 1);
        let batch = batcher.flush(7).expect("取批成功").expect("非空");
        assert_eq!(batch.seq, 7);
        assert_eq!(batch.events, vec![key_down(0x41)]);
        assert!(batcher.is_empty());
    }

    /// 空队列 flush 返回 None，take 返回空列表。
    #[test]
    fn empty_batcher_returns_nothing() {
        let mut batcher = InputBatcher::with_defaults();
        assert_eq!(batcher.take().expect("空取成功"), Vec::new());
        assert!(batcher.flush(0).expect("空刷成功").is_none());
    }
}
