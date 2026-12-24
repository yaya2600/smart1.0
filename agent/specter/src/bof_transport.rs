//! BOF 可用的 KCP 可靠流桥接（`SlTransportSend` / `SlTransportRecv` 导出）。
//!
//! 用途：BOF 拿不到 Rust 的 socket 类型，但文件传输（2515 / 2530 / 2560 / 2600）需要一条
//! 「有序、可靠、可重传」的通道。这里把屏幕 UDP socket 上那条 KCP lane 的会话
//! 句柄直接借给 BOF 线程，按通道号复用同一条连接：
//!
//! ```text
//! 消息载荷 = [chan_id 小端 u32][BOF 自己的字节]
//! ```
//!
//! 为什么复用 2601 屏幕 UDP socket 而不是另开一条：agent 对外只开两条链路口，
//! 另开一条就要再做一次寻址、鉴权、NAT 穿透；屏幕 socket 已经和 teamserver
//! 建立了同一个 peer，KCP 段头里的 conv 又由会话密钥派生，天然只认同一次握手
//! 的对端。屏幕 UDP 固定 2601（`core/src/screen_udp.rs`），2590 是承载启动载荷的
//! 命令通道，与这条 KCP lane 无关。代价是「不推屏幕就没有这条通道」，记录在
//! PLAN 的已知限制里。
//!
//! 返回约定（与 C 侧 `bofs/file_transfer` 对齐）：
//! - `SlTransportSend`：`>0` 被接受的字节数、`0` 窗口不足请稍后重试、
//!   `-1` 没有会话（未推流 / 链路已判死）、`-2` 参数或长度非法。
//! - `SlTransportRecv`：`>0` 读到的字节数、`0` 超时无数据、
//!   `-1` 没有会话、`-2` 参数非法。
//!
//! 整条消息要么整段入队、要么返回 `0`：KCP 的 `push_payload` 窗口不足时会
//! 接受「装得下的前几段」，若调用方照这个语义重试，一条消息会被拆到两次发送
//! 里，接收侧按 `frg` 重组时直接对不上。所以这里先用 `available_window()`
//! 判整条消息的段数，装不下就整条拒收。

#![allow(unsafe_code)] // 本模块只是把 KCP 会话包成 C ABI，安全性由 BOF 调用方保证

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use red_cell_common::transport::kcp::{KCP_MSS_BYTES, KCP_SND_WND, KcpSession};
use tracing::warn;

/// 通道头长度：通道号小端 `u32`。
///
/// 与 teamserver 侧 `2515 / 2530 / 2560 / 2600` 的分派键对齐
/// （见 `core/src/screen_udp_kcp_dispatch.rs`），改动等于改协议。
const TRANSPORT_HEADER_LEN: usize = 4;

/// v2 通道头里 request_id 的长度（u32 小端）。
///
/// 只有 Rust 侧下载回调这样发；BOF 的 SlTransportSend 仍然用 v1 头。
const TRANSPORT_REQUEST_ID_LEN: usize = 4;

/// 单条消息允许的最大 KCP 段数。
///
/// 取发送窗口 [`KCP_SND_WND`]：比它大的消息永远凑不齐窗口，`send` 会一直
/// 返回 `0`，调用方死等。段头 `frg` 是 `u8`（最多 256 段）也在这里一并兜住。
const MAX_MESSAGE_SEGMENTS: usize = KCP_SND_WND as usize;

/// 收端条件变量等待的兜底上限。
///
/// 正常路径由屏幕 UDP 线程收到 KCP 数据报后调用 [`notify_transport_progress`]
/// 立即唤醒；这里只防「通知遗漏或会话在别处被喂数据」时永久阻塞，兼顾及时性
/// 与 CPU 占用。
const TRANSPORT_RECV_FALLBACK_WAIT: Duration = Duration::from_secs(1);

/// 参数或长度非法。
const TRANSPORT_ERR_ARGUMENT: i32 = -2;
/// 当前线程没有可用的 KCP 会话（未推流、链路已判死、锁中毒）。
const TRANSPORT_ERR_SESSION: i32 = -1;
/// 暂无数据 / 窗口不足，稍后重试。
const TRANSPORT_NO_DATA: i32 = 0;

thread_local! {
    /// 当前 BOF 线程借用的 KCP 会话。
    ///
    /// 线程局部而不是全局：BOF 结束（线程退出）句柄自动失效，不会把一条已经
    /// 停掉的会话留给下一个 BOF。`install` / `clear` 由 `coffeeldr` 与
    /// `dispatch::assembly` 在 BOF 执行前后成对调用。
    static BOF_TRANSPORT: RefCell<Option<Arc<Mutex<KcpSession>>>> = const { RefCell::new(None) };

    /// 非本通道（或一次装不下）的消息暂存区，按通道号分队列。
    ///
    /// KCP 的 `recv` 只保证「取出一条完整消息」，不区分通道；一个 BOF 线程可能
    /// 同时读两条通道，取到别的通道的消息不能丢，只能先存着等对应通道来取。
    static BOF_STASH: RefCell<HashMap<u32, VecDeque<Vec<u8>>>> =
        RefCell::new(HashMap::new());
}

/// BOF 传输收端的唤醒状态：单调递增代数 + 条件变量。
///
/// 屏幕 UDP 线程每喂完一个 KCP 数据报就递增代数并 `notify_all`；BOF 线程在
/// `SlTransportRecv` 里把「检查会话前读到的代数」与当前值比较，避免检查完到
/// 进入等待之间发生通知造成的丢唤醒。
fn transport_recv_notify() -> &'static (Mutex<u64>, Condvar) {
    static NOTIFY: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
    NOTIFY.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

/// 通知等待中的 BOF 接收线程：KCP 会话可能刚收到新数据。
pub(crate) fn notify_transport_progress() {
    let (lock, condvar) = transport_recv_notify();
    if let Ok(mut generation) = lock.lock() {
        *generation = generation.wrapping_add(1);
        condvar.notify_all();
    }
}

/// 读取当前通知代数；用于在检查会话前做快照，防止丢唤醒。
fn transport_progress_generation() -> u64 {
    let (lock, _) = transport_recv_notify();
    lock.lock().map(|generation| *generation).unwrap_or(0)
}

/// 等待通知代数变化、兜底超时或截止时间到达。
fn wait_for_transport_progress(observed: u64, deadline: Instant) {
    let (lock, condvar) = transport_recv_notify();
    let Ok(mut generation) = lock.lock() else {
        return;
    };
    while *generation == observed {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let wait = deadline.saturating_duration_since(now).min(TRANSPORT_RECV_FALLBACK_WAIT);
        match condvar.wait_timeout(generation, wait) {
            Ok((guard, _)) => generation = guard,
            Err(_) => return,
        }
    }
}

/// 把 KCP 会话挂到当前线程（`None` 表示不提供传输，等价于 [`clear`]）。
pub(crate) fn install(session: Option<Arc<Mutex<KcpSession>>>) {
    BOF_TRANSPORT.with(|cell| {
        *cell.borrow_mut() = session;
    });
    // 新会话的通道号可能和上一条相同，残留消息会串到新 BOF 里。
    BOF_STASH.with(|cell| cell.borrow_mut().clear());
}

/// 摘掉当前线程的 KCP 会话并清空暂存；BOF 结束时必须调用。
pub(crate) fn clear() {
    install(None);
}

/// 取当前线程借用的会话句柄。
fn current_session() -> Option<Arc<Mutex<KcpSession>>> {
    BOF_TRANSPORT.with(|cell| cell.borrow().as_ref().map(Arc::clone))
}

/// 一次「整条入队」尝试的结果。
///
/// 拆成枚举而不是直接回 `i32`，是因为调用方要区分两种失败：下载回调遇到
/// [`SendOutcome::NoSession`] 必须回落 HTTP，遇到 [`SendOutcome::WindowFull`]
/// 则应留在本地队列稍后整条重试；混成一个返回码会丢语义。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    /// 整条消息已进 KCP 发送队列，携带被接受的载荷字节数（不含 4 字节通道头）。
    Accepted(usize),
    /// 发送窗口装不下整条消息，一个字节都没入队；调用方稍后整条重试。
    WindowFull,
    /// 没有可用会话（未推流 / 链路已判死 / 锁中毒）。
    NoSession,
    /// 参数或长度非法（空载荷、超出单条消息段数上限）。
    Invalid,
}

/// 拼一条完整的 KCP 消息：通道头 + 载荷。
///
/// `request_id` 为 `None` 时发 v1 头 `[chan]`，`Some` 时发 v2 头
/// `[chan|FLAG][request_id]`。单独抽出来是为了让单测能直接断言字节布局，
/// 不必去翻 KCP 内部队列。
fn build_channel_message(chan: u32, request_id: Option<u32>, payload: &[u8]) -> Vec<u8> {
    let header_len = match request_id {
        None => TRANSPORT_HEADER_LEN,
        Some(_) => TRANSPORT_HEADER_LEN + TRANSPORT_REQUEST_ID_LEN,
    };
    let mut message = Vec::with_capacity(header_len + payload.len());
    // v2 标志只能置在通道号最高位，core 拆头时会原样剥掉。
    let channel_word = match request_id {
        None => chan,
        Some(_) => chan | crate::agent::kcp_channels::KCP_CHANNEL_V2_FLAG,
    };
    message.extend_from_slice(&channel_word.to_le_bytes());
    if let Some(request_id) = request_id {
        message.extend_from_slice(&request_id.to_le_bytes());
    }
    message.extend_from_slice(payload);
    message
}

/// 在指定会话上把一条 v1 消息（无 request_id）整条入队。
///
/// BOF 的 `SlTransportSend` 只有通道号和载荷，没有 request_id，走这条。
pub(crate) fn send_on_session(
    session: &Arc<Mutex<KcpSession>>,
    chan: u32,
    payload: &[u8],
) -> SendOutcome {
    send_on_session_with_request_id(session, chan, None, payload)
}

/// 在指定会话上把一条消息整条入队，可携带 request_id（v2 头）。
///
/// FFI 与 Rust 侧下载回调共用这一份逻辑，避免两处各写一遍「锁 + 判窗 + 拼头」
/// 后语义漂移。调用方负责在拿到 [`SendOutcome::Accepted`] 后推进 `tick`，
/// 本函数不碰 socket。
pub(crate) fn send_on_session_with_request_id(
    session: &Arc<Mutex<KcpSession>>,
    chan: u32,
    request_id: Option<u32>,
    payload: &[u8],
) -> SendOutcome {
    if payload.is_empty() {
        return SendOutcome::Invalid;
    }
    let message = build_channel_message(chan, request_id, payload);
    let segments = message.len().div_ceil(KCP_MSS_BYTES);
    if segments > MAX_MESSAGE_SEGMENTS {
        warn!(
            chan,
            len = payload.len(),
            segments,
            max_segments = MAX_MESSAGE_SEGMENTS,
            "KCP 消息超出单条上限，需要调用方先切片"
        );
        return SendOutcome::Invalid;
    }

    let mut session = match session.lock() {
        Ok(session) => session,
        Err(_) => {
            warn!(chan, "KCP 会话锁中毒");
            return SendOutcome::NoSession;
        }
    };
    // 整条装不下就整条拒收：KCP 只会接受「装得下的前几段」，
    // 让调用方按部分成功重试会把一条消息撕成两次发送。
    if session.available_window() < segments {
        return SendOutcome::WindowFull;
    }

    let accepted = session.send(&message, crate::agent::screen_udp_kcp::elapsed_ms());
    if accepted != message.len() {
        // 窗口判定与 `send` 之间没有别人能插入（同一把锁），走到这里说明
        // 发送队列内部还有更严格的限制。按「没有会话」上报，调用方重试或
        // 回落，避免把半条消息留在 KCP 队列里。
        warn!(
            chan,
            len = payload.len(),
            accepted,
            expected = message.len(),
            "KCP 只接受了部分字节，丢弃本次发送"
        );
        return SendOutcome::NoSession;
    }
    SendOutcome::Accepted(payload.len())
}

/// `int32_t SlTransportSend(uint32_t chan_id, const void *buf, uint32_t len)`
///
/// 把一条消息整条塞进 KCP 发送队列。返回被接受的字节数（= `len`），
/// 窗口不足返回 `0`（整条未入队，调用方稍后整条重试）。
pub(crate) unsafe extern "C" fn sl_transport_send(chan_id: u32, buf: *const u8, len: usize) -> i32 {
    if buf.is_null() || len == 0 {
        return TRANSPORT_ERR_ARGUMENT;
    }
    let Some(session) = current_session() else {
        return TRANSPORT_ERR_SESSION;
    };
    // SAFETY: 调用方（BOF）保证 `buf` 在本次调用期间指向至少 `len` 个可读字节。
    let payload = unsafe { std::slice::from_raw_parts(buf, len) };
    match send_on_session(&session, chan_id, payload) {
        SendOutcome::Accepted(bytes) => i32::try_from(bytes).unwrap_or(i32::MAX),
        SendOutcome::WindowFull => TRANSPORT_NO_DATA,
        SendOutcome::NoSession => TRANSPORT_ERR_SESSION,
        SendOutcome::Invalid => TRANSPORT_ERR_ARGUMENT,
    }
}

/// `int32_t SlTransportRecv(uint32_t chan_id, void *buf, uint32_t max, uint32_t timeout_ms)`
///
/// 读一条发往 `chan_id` 的完整消息。`timeout_ms = 0` 只试一次。
/// 消息比 `max` 长时整条丢弃（不留半条，避免下一次读把两条接在一起）。
pub(crate) unsafe extern "C" fn sl_transport_recv(
    chan_id: u32,
    buf: *mut u8,
    max: usize,
    timeout_ms: u32,
) -> i32 {
    if buf.is_null() || max == 0 {
        return TRANSPORT_ERR_ARGUMENT;
    }
    let Some(session) = current_session() else {
        return TRANSPORT_ERR_SESSION;
    };
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));

    loop {
        // 先看暂存：上一个通道号取消息时可能顺手把本通道的消息带出来了。
        if let Some(message) = take_stashed(chan_id) {
            if message.len() <= max {
                // SAFETY: 调用方保证 `buf` 指向至少 `max` 个可写字节，
                // 且 `message.len() <= max`。
                unsafe { std::ptr::copy_nonoverlapping(message.as_ptr(), buf, message.len()) };
                return i32::try_from(message.len()).unwrap_or(i32::MAX);
            }
            warn!(chan_id, len = message.len(), max, "SlTransportRecv: 缓冲太小，丢弃队头消息");
            continue;
        }

        // 在检查会话前记录通知代数：检查之后、进入等待之前到达的通知不会丢。
        let observed_generation = transport_progress_generation();
        let message = match session.lock() {
            Ok(mut session) => session.recv(),
            Err(_) => {
                warn!(chan_id, "SlTransportRecv: KCP 会话锁中毒");
                return TRANSPORT_ERR_SESSION;
            }
        };
        match message {
            Some(message) => {
                if message.len() < TRANSPORT_HEADER_LEN {
                    // 少于 4 字节连通道号都没有，只能丢。合法发送侧不会产生。
                    warn!(chan_id, len = message.len(), "SlTransportRecv: 消息短于通道头，丢弃");
                    continue;
                }
                let (target_bytes, payload) = message.split_at(TRANSPORT_HEADER_LEN);
                let target = u32::from_le_bytes([
                    target_bytes[0],
                    target_bytes[1],
                    target_bytes[2],
                    target_bytes[3],
                ]);
                if target == chan_id && payload.len() <= max {
                    // SAFETY: 同上，`payload.len() <= max`。
                    unsafe {
                        std::ptr::copy_nonoverlapping(payload.as_ptr(), buf, payload.len());
                    }
                    return i32::try_from(payload.len()).unwrap_or(i32::MAX);
                }
                // 别的通道，或本通道但缓冲不够：先存着，本通道下一轮处理。
                stash(target, payload.to_vec());
            }
            None => {
                if timeout_ms == 0 || Instant::now() >= deadline {
                    return TRANSPORT_NO_DATA;
                }
                wait_for_transport_progress(observed_generation, deadline);
            }
        }
    }
}

/// 从暂存区取本通道队头消息。
fn take_stashed(chan_id: u32) -> Option<Vec<u8>> {
    BOF_STASH.with(|cell| {
        let mut stash = cell.borrow_mut();
        let queue = stash.get_mut(&chan_id)?;
        let message = queue.pop_front();
        if queue.is_empty() {
            stash.remove(&chan_id);
        }
        message
    })
}

/// 把一条不匹配的消息压进对应通道的暂存队列。
fn stash(chan_id: u32, payload: Vec<u8>) {
    BOF_STASH.with(|cell| {
        cell.borrow_mut().entry(chan_id).or_default().push_back(payload);
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 测试用连接号；收发两侧一致即可。
    const CONV: u32 = 0x0102_0304;
    /// 测试用通道号。
    const CHAN: u32 = 7;

    /// 每个用例开始前把线程局部状态清干净。
    fn reset() {
        clear();
        BOF_STASH.with(|cell| cell.borrow_mut().clear());
    }

    /// 装一个空会话，返回句柄供用例检查内部状态。
    fn install_session() -> Arc<Mutex<KcpSession>> {
        let session = Arc::new(Mutex::new(KcpSession::new(CONV)));
        install(Some(Arc::clone(&session)));
        session
    }

    #[test]
    fn send_without_session_reports_error() {
        reset();
        let payload = [0u8; 8];
        let rc = unsafe { sl_transport_send(CHAN, payload.as_ptr(), payload.len()) };
        assert_eq!(rc, TRANSPORT_ERR_SESSION);
    }

    #[test]
    fn send_rejects_null_buffer_and_empty_payload() {
        reset();
        let _session = install_session();
        assert_eq!(unsafe { sl_transport_send(CHAN, std::ptr::null(), 8) }, TRANSPORT_ERR_ARGUMENT);
        let payload = [0u8; 1];
        assert_eq!(unsafe { sl_transport_send(CHAN, payload.as_ptr(), 0) }, TRANSPORT_ERR_ARGUMENT);
    }

    #[test]
    fn send_rejects_message_over_one_window() {
        reset();
        let _session = install_session();
        // 129 段：比发送窗口多一段，永远等不到足够窗口，必须直接拒。
        let len = MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN + 1;
        let payload = vec![0u8; len];
        let rc = unsafe { sl_transport_send(CHAN, payload.as_ptr(), payload.len()) };
        assert_eq!(rc, TRANSPORT_ERR_ARGUMENT);
    }

    #[test]
    fn send_accepts_message_that_exactly_fills_window() {
        reset();
        let session = install_session();
        // 恰好 128 段（含 4 字节通道头），应整条被接受。
        let len = MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN;
        let payload = vec![0u8; len];
        let rc = unsafe { sl_transport_send(CHAN, payload.as_ptr(), payload.len()) };
        assert_eq!(rc, i32::try_from(len).unwrap());
        assert_eq!(session.lock().unwrap().available_window(), 0);
    }

    #[test]
    fn send_returns_retry_when_window_is_exhausted_without_tearing() {
        reset();
        let session = install_session();
        let full = vec![0u8; MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN];
        let rc = unsafe { sl_transport_send(CHAN, full.as_ptr(), full.len()) };
        assert_eq!(rc, i32::try_from(full.len()).unwrap());

        // 窗口已满：整条拒收，窗口不能被再占掉哪怕一段。
        let extra = [0u8; 8];
        let rc = unsafe { sl_transport_send(CHAN, extra.as_ptr(), extra.len()) };
        assert_eq!(rc, TRANSPORT_NO_DATA);
        assert_eq!(session.lock().unwrap().available_window(), 0);
    }

    #[test]
    fn send_on_session_rejects_empty_payload() {
        reset();
        let session = install_session();
        assert_eq!(send_on_session(&session, CHAN, &[]), SendOutcome::Invalid);
    }

    #[test]
    fn send_on_session_rejects_message_over_one_window() {
        reset();
        let session = install_session();
        let len = MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN + 1;
        let payload = vec![0u8; len];
        assert_eq!(send_on_session(&session, CHAN, &payload), SendOutcome::Invalid);
    }

    #[test]
    fn send_on_session_reports_window_full_without_tearing() {
        reset();
        let session = install_session();
        let full = vec![0u8; MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN];
        assert_eq!(send_on_session(&session, CHAN, &full), SendOutcome::Accepted(full.len()));
        assert_eq!(session.lock().unwrap().available_window(), 0);

        // 窗口已满：整条拒收，窗口不能再被占掉一段。
        let extra = [0u8; 8];
        assert_eq!(send_on_session(&session, CHAN, &extra), SendOutcome::WindowFull);
        assert_eq!(session.lock().unwrap().available_window(), 0);
    }

    #[test]
    fn send_on_session_accepts_message_that_exactly_fills_window() {
        reset();
        let session = install_session();
        let len = MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN;
        let payload = vec![0u8; len];
        assert_eq!(send_on_session(&session, CHAN, &payload), SendOutcome::Accepted(len));
    }

    #[test]
    fn recv_routes_stashed_messages_by_channel() {
        reset();
        let _session = install_session();
        stash(5, vec![1, 2, 3]);
        stash(6, vec![9, 8, 7, 6]);

        let mut buf = [0u8; 8];
        let rc = unsafe { sl_transport_recv(5, buf.as_mut_ptr(), buf.len(), 0) };
        assert_eq!(rc, 3);
        assert_eq!(&buf[..3], &[1, 2, 3]);

        let rc = unsafe { sl_transport_recv(6, buf.as_mut_ptr(), buf.len(), 0) };
        assert_eq!(rc, 4);
        assert_eq!(&buf[..4], &[9, 8, 7, 6]);
    }

    #[test]
    fn recv_drops_message_larger_than_buffer() {
        reset();
        let _session = install_session();
        stash(CHAN, vec![1, 2, 3, 4, 5]);

        let mut buf = [0u8; 2];
        let rc = unsafe { sl_transport_recv(CHAN, buf.as_mut_ptr(), buf.len(), 0) };
        assert_eq!(rc, TRANSPORT_NO_DATA);
        // 队头已整条丢弃，不会在下次读里出现半条。
        assert!(take_stashed(CHAN).is_none());
    }

    #[test]
    fn recv_without_session_reports_error() {
        reset();
        let mut buf = [0u8; 4];
        let rc = unsafe { sl_transport_recv(CHAN, buf.as_mut_ptr(), buf.len(), 0) };
        assert_eq!(rc, TRANSPORT_ERR_SESSION);
    }

    #[test]
    fn recv_rejects_null_buffer_and_zero_capacity() {
        reset();
        let _session = install_session();
        assert_eq!(
            unsafe { sl_transport_recv(CHAN, std::ptr::null_mut(), 4, 0) },
            TRANSPORT_ERR_ARGUMENT
        );
        let mut buf = [0u8; 4];
        assert_eq!(
            unsafe { sl_transport_recv(CHAN, buf.as_mut_ptr(), 0, 0) },
            TRANSPORT_ERR_ARGUMENT
        );
    }

    #[test]
    fn clear_drops_session_and_stash() {
        reset();
        let _session = install_session();
        stash(CHAN, vec![1]);
        clear();
        assert!(current_session().is_none());
        assert!(take_stashed(CHAN).is_none());
    }

    #[test]
    fn build_channel_message_emits_v1_header_without_request_id() {
        let message = build_channel_message(CHAN, None, &[1, 2]);
        assert_eq!(message.len(), TRANSPORT_HEADER_LEN + 2);
        assert_eq!(&message[..TRANSPORT_HEADER_LEN], &CHAN.to_le_bytes());
        assert_eq!(&message[TRANSPORT_HEADER_LEN..], &[1, 2]);
    }

    #[test]
    fn build_channel_message_emits_v2_header_with_request_id() {
        let message = build_channel_message(CHAN, Some(77), &[1, 2]);
        let expected_channel = CHAN | crate::agent::kcp_channels::KCP_CHANNEL_V2_FLAG;
        assert_eq!(message.len(), TRANSPORT_HEADER_LEN + TRANSPORT_REQUEST_ID_LEN + 2);
        // 通道号最高位必须置上 v2 标志，否则 core 会按 v1 解析载荷。
        assert_eq!(&message[..TRANSPORT_HEADER_LEN], &expected_channel.to_le_bytes());
        assert_eq!(
            &message[TRANSPORT_HEADER_LEN..TRANSPORT_HEADER_LEN + TRANSPORT_REQUEST_ID_LEN],
            &77u32.to_le_bytes()
        );
        assert_eq!(&message[TRANSPORT_HEADER_LEN + TRANSPORT_REQUEST_ID_LEN..], &[1, 2]);
    }

    #[test]
    fn send_on_session_with_request_id_accounts_for_v2_header() {
        reset();
        let session = install_session();
        // v2 头比 v1 多 4 字节，单条消息的最大载荷相应少 4 字节：
        // 恰好铺满发送窗口时仍应被整条接受。
        let max_payload =
            MAX_MESSAGE_SEGMENTS * KCP_MSS_BYTES - TRANSPORT_HEADER_LEN - TRANSPORT_REQUEST_ID_LEN;
        let full = vec![0u8; max_payload];
        assert_eq!(
            send_on_session_with_request_id(&session, CHAN, Some(1), &full),
            SendOutcome::Accepted(max_payload)
        );
        assert_eq!(session.lock().unwrap().available_window(), 0);

        // 窗口已满：整条拒收，窗口不能再被占掉一段。
        let extra = [0u8; 1];
        assert_eq!(
            send_on_session_with_request_id(&session, CHAN, Some(2), &extra),
            SendOutcome::WindowFull
        );
        assert_eq!(session.lock().unwrap().available_window(), 0);
    }

    #[test]
    fn send_on_session_with_request_id_rejects_empty_payload() {
        reset();
        let session = install_session();
        assert_eq!(
            send_on_session_with_request_id(&session, CHAN, Some(1), &[]),
            SendOutcome::Invalid
        );
    }

    /// 收端阻塞期间由生产方喂入 KCP 数据报并 notify，应立即被唤醒取到消息，
    /// 而不是等到兜底超时或整个 timeout_ms 到期。
    #[test]
    fn recv_wakes_on_notify_before_timeout() {
        reset();
        let key = [0x42u8; 32];
        let session = Arc::new(Mutex::new(KcpSession::from_session_id(&key)));
        let mut client = KcpSession::from_session_id(&key);
        let payload = [0xABu8; 6];
        let mut message = Vec::new();
        message.extend_from_slice(&CHAN.to_le_bytes());
        message.extend_from_slice(&payload);
        assert_eq!(client.send(&message, 0), message.len());
        let datagrams = client.tick(10);
        assert!(!datagrams.is_empty(), "client tick 应产出 KCP 数据报");

        let session_for_thread = Arc::clone(&session);
        let handle = std::thread::spawn(move || {
            install(Some(session_for_thread));
            let mut buf = [0u8; 32];
            let rc = unsafe { sl_transport_recv(CHAN, buf.as_mut_ptr(), buf.len(), 3000) };
            clear();
            (rc, buf)
        });

        // 给接收线程一点时间进入等待，再喂入数据报并唤醒。
        std::thread::sleep(Duration::from_millis(30));
        {
            let mut guard = session.lock().unwrap();
            for datagram in &datagrams {
                let _ = guard.on_datagram(datagram, 20);
            }
        }
        let wake_started = Instant::now();
        notify_transport_progress();
        let (rc, buf) = handle.join().unwrap();
        let wake_elapsed = wake_started.elapsed();

        assert_eq!(rc, i32::try_from(payload.len()).unwrap());
        assert_eq!(&buf[..payload.len()], &payload);
        assert!(
            wake_elapsed < Duration::from_millis(500),
            "条件变量通知应快速唤醒接收线程，实际耗时 {wake_elapsed:?}"
        );
    }
}
