//! 桌面会话状态探测（S11）。
//!
//! 为什么需要它：Windows Graphics Capture 在 RDP 断开、会话切走时不会报错，
//! `TryGetNextFrame` 只会一直返回「无新帧」；会话恢复后 WGC 也不会自愈。
//! 2026-10-24 实测：会话 1 从 `Disc` 切回物理控制台后，`captured_frames`
//! 连续三分钟停在 485，编码器每秒重发约 2 帧旧画面，UI 表现为「画面卡死」。
//! 因此必须靠 WTS 会话状态跃迁识别恢复，再主动重建整条采集管线。

#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use tracing::info;
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSActive, WTSConnectState, WTSFreeMemory,
    WTSQuerySessionInformationW,
};

/// 会话状态轮询间隔，单位毫秒。
///
/// WTS 查询是一次本地调用，1 秒一次的开销可以忽略；更短没有收益，
/// 用户也感知不到 1 秒以内的恢复延迟。
const SESSION_POLL_INTERVAL: Duration = Duration::from_millis(1000);

/// 会话状态，只保留「当前是否有可采集桌面」这个业务维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// `WTSActive`：已登录且会话有可见桌面，可以采集。
    Active,
    /// 已断开、未登录、初始化中等，没有可采集的桌面。
    Inactive,
    /// WTS 查询失败；只用于初始化，不参与跃迁判断。
    Unknown,
}

/// 一次轮询得到的跃迁结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTransition {
    /// 没有跨越「活动 / 非活动」边界。
    None,
    /// 从非活动变为活动：采集管线已失效，需要重建。
    Resumed,
    /// 从活动变为非活动：桌面已不可采集，应暂停抓帧。
    Suspended,
}

/// 根据前后两次状态判断跃迁。
///
/// 抽成纯函数，便于脱离 Windows API 做单元测试。
pub fn classify_transition(previous: SessionState, current: SessionState) -> SessionTransition {
    match (previous, current) {
        // 已经活动且仍然活动：无需干预。
        (SessionState::Active, SessionState::Active) => SessionTransition::None,
        // 断开后恢复：WGC/DXGI 都可能停在旧会话上，必须重建。
        (SessionState::Inactive, SessionState::Active) => SessionTransition::Resumed,
        // 首次查询失败后恢复：同样按恢复处理，宁可多重建一次。
        (SessionState::Unknown, SessionState::Active) => SessionTransition::Resumed,
        // 会话掉线：立即暂停，避免继续重发旧画面。
        (SessionState::Active, SessionState::Inactive) => SessionTransition::Suspended,
        // 其余组合（含 Unknown 兜底）不触发动作。
        _ => SessionTransition::None,
    }
}

/// 会话状态看门狗：限流轮询并输出跃迁。
pub struct SessionWatch {
    /// 上一次成功查询到的状态。
    last_state: SessionState,
    /// 上一次查询时刻，用于限流。
    last_poll: Instant,
}

impl SessionWatch {
    /// 创建看门狗，并以当前真实状态作为基线。
    pub fn new() -> Self {
        let state = query_session_state().unwrap_or(SessionState::Unknown);
        info!(state = ?state, "桌面会话状态看门狗已启动");
        Self { last_state: state, last_poll: Instant::now() }
    }

    /// 当前是否处于可采集的活动会话。
    pub fn is_active(&self) -> bool {
        matches!(self.last_state, SessionState::Active)
    }

    /// 按固定间隔轮询；只有跨越活动/非活动边界时才返回跃迁。
    pub fn poll(&mut self) -> SessionTransition {
        let now = Instant::now();
        if now.saturating_duration_since(self.last_poll) < SESSION_POLL_INTERVAL {
            return SessionTransition::None;
        }
        self.last_poll = now;

        let Some(current) = query_session_state() else {
            // 查询失败时保留上一次状态：一次 API 抖动不能触发重建。
            return SessionTransition::None;
        };
        let transition = classify_transition(self.last_state, current);
        if transition != SessionTransition::None {
            info!(from = ?self.last_state, to = ?current, "桌面会话状态发生变化");
        }
        self.last_state = current;
        transition
    }
}

impl Default for SessionWatch {
    fn default() -> Self {
        Self::new()
    }
}

/// 查询当前进程所在会话的连接状态。
///
/// 返回 `None` 表示 WTS 查询失败；调用方应保留上一次已知状态。
fn query_session_state() -> Option<SessionState> {
    // WTSConnectState 返回一个 DWORD；按 PWSTR 接收只是 API 的统一出参形式。
    let mut buffer: *mut u16 = std::ptr::null_mut();
    let mut bytes: u32 = 0;

    // SAFETY: buffer/bytes 都是本栈上的有效指针；调用成功后 buffer 由系统
    // 分配，必须用 WTSFreeMemory 归还。这里只读取前 4 字节的状态值。
    let ok = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &mut buffer,
            &mut bytes,
        )
    };
    if ok == 0 || buffer.is_null() || bytes < 4 {
        return None;
    }

    // SAFETY: 上面的检查保证 buffer 至少可读 4 字节。
    let raw = unsafe { *(buffer as *const i32) };
    // SAFETY: buffer 由 WTSQuerySessionInformationW 分配，必须交回系统释放。
    unsafe { WTSFreeMemory(buffer as *mut core::ffi::c_void) };

    Some(if raw == WTSActive { SessionState::Active } else { SessionState::Inactive })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_to_inactive_is_suspended() {
        assert_eq!(
            classify_transition(SessionState::Active, SessionState::Inactive),
            SessionTransition::Suspended
        );
    }

    #[test]
    fn inactive_to_active_is_resumed() {
        assert_eq!(
            classify_transition(SessionState::Inactive, SessionState::Active),
            SessionTransition::Resumed
        );
    }

    #[test]
    fn steady_state_does_nothing() {
        assert_eq!(
            classify_transition(SessionState::Active, SessionState::Active),
            SessionTransition::None
        );
        assert_eq!(
            classify_transition(SessionState::Inactive, SessionState::Inactive),
            SessionTransition::None
        );
    }

    #[test]
    fn unknown_does_not_trigger_suspend() {
        // 查询抖动到 Unknown 不能被当成掉线，否则会误暂停推流。
        assert_eq!(
            classify_transition(SessionState::Active, SessionState::Unknown),
            SessionTransition::None
        );
        // 首次查询失败后恢复为活动：按恢复处理，允许重建一次。
        assert_eq!(
            classify_transition(SessionState::Unknown, SessionState::Active),
            SessionTransition::Resumed
        );
    }
}
