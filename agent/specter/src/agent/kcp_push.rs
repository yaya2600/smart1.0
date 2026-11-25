//! KCP 回调待发队列。
//!
//! 下载回调优先走 KCP：窗口够就整条入队；窗口不够时不能半条发送，也不能
//! 直接丢掉，只能整条留在本地等下一轮重试。本队列就是这段暂存区。
//!
//! 顺序纪律：同一个下载句柄的 WRITE / CLOSE 必须严格按生成顺序出队。
//! 因此队列是单条 FIFO，且一旦队头因窗口不足停下，后面的包一律不越过它
//! 先发——否则 core 会先看到 CLOSE 再看到 WRITE，文件内容直接缺失。
//!
//! 会话消失（`NoSession`）时不保留：调用方必须把剩余条目按序改走加密 HTTP，
//! 因为此时新数据已经只能走 HTTP；若旧条目还留在队列里等重连，就会排在
//! 新数据后面落地，同样会让 core 收到错位的文件内容。

use std::collections::VecDeque;

use tracing::warn;

use crate::bof_transport::SendOutcome;

/// 待发回调条数上限。
///
/// 与屏幕通道 `SCREEN_CHANNEL_MAX_OUTBOX_DATAGRAMS` 同量级，取 512：一轮
/// 512 KB 下载最多切成 4 个 WRITE 子包，512 条足够容纳上百个下载句柄的
/// 一整轮输出。超限时拒收：下载句柄还在，下一轮 `push_chunks` 会重新生成，
/// 丢的只是这一轮的副本，不会丢文件数据。
pub(crate) const KCP_PUSH_MAX_QUEUED_PACKETS: usize = 512;

/// 待发队列的停止原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrainStop {
    /// 队列已排空，没有滞留。
    Drained,
    /// 发送窗口不足：队头保留，后续轮次按序重试。
    WindowFull,
    /// KCP 会话不存在：调用方应把剩余条目按序改走 HTTP 回落。
    NoSession,
}

/// KCP 待发回调队列。
///
/// 每个条目除通道号外还带着最初的 `command_id` / `request_id`：KCP 数据面
/// 只用通道号和回调体，但一旦会话消失需要改走 HTTP，就必须用这两个字段
/// 重新拼出加密回调信封。省掉它们就只能把数据悄悄丢掉。
#[derive(Debug, Default)]
pub(crate) struct KcpPushQueue {
    /// FIFO：队头最早生成，必须先发。
    queue: VecDeque<(u32, u32, u32, Vec<u8>)>,
}

impl KcpPushQueue {
    /// 建一个空队列。
    pub(crate) fn new() -> Self {
        Self { queue: VecDeque::new() }
    }

    /// 当前积压条数；排障日志与单测用。
    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }

    /// 队列是否为空。
    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 入队一条回调体。
    ///
    /// `Err(payload)` 把原数据还回去，让调用方可以立刻回落 HTTP，而不是
    /// 把这一包悄悄丢掉。满载只应出现在极端积压时，正常一轮远小于上限。
    pub(crate) fn push(
        &mut self,
        channel: u32,
        command_id: u32,
        request_id: u32,
        payload: Vec<u8>,
    ) -> Result<(), Vec<u8>> {
        if self.queue.len() >= KCP_PUSH_MAX_QUEUED_PACKETS {
            warn!(
                channel,
                bytes = payload.len(),
                queued = self.queue.len(),
                "KCP 待发队列已满，拒绝本条回调"
            );
            return Err(payload);
        }
        self.queue.push_back((channel, command_id, request_id, payload));
        Ok(())
    }

    /// 取出队头条目（通道号、命令 id、请求 id、回调体）。
    ///
    /// 供 `NoSession` 回落使用：调用方按顺序弹出并走 HTTP，保证 core 收到
    /// 的分片顺序与生成顺序一致。
    pub(crate) fn pop_front(&mut self) -> Option<(u32, u32, u32, Vec<u8>)> {
        self.queue.pop_front()
    }

    /// 按 FIFO 顺序尝试用 KCP 排空队列；返回停止原因。
    ///
    /// 闭包拿到 `(通道号, request_id, 回调体)`：request_id 以前在出队时被丢掉，
    /// 导致 core 只能收到 request 0（PLAN 11.91#1），现在原样带进 v2 通道头。
    ///
    /// 四种结果的处理：
    /// - `Accepted`：出队，继续下一条；
    /// - `WindowFull`：链路暂时发不了，原地保留队头并停手，下一轮整条重试
    ///   （顺序不能乱）；
    /// - `NoSession`：KCP 已经不可用，原地保留并停手，由调用方按序改走
    ///   HTTP 回落；
    /// - `Invalid`：这条永远发不出去（空载荷 / 超长），记警告后丢弃，
    ///   不能让一个坏包堵死后面所有下载。
    pub(crate) fn drain<F>(&mut self, mut send: F) -> DrainStop
    where
        F: FnMut(u32, u32, &[u8]) -> SendOutcome,
    {
        loop {
            // 先把队头字段拷出来，避免 `front()` 的不可变借用活到 `pop_front()`。
            let Some(front) = self.queue.front() else {
                return DrainStop::Drained;
            };
            let channel = front.0;
            let request_id = front.2;
            let bytes = front.3.len();
            match send(channel, request_id, &front.3) {
                SendOutcome::Accepted(_) => {
                    self.queue.pop_front();
                }
                SendOutcome::WindowFull => return DrainStop::WindowFull,
                SendOutcome::NoSession => return DrainStop::NoSession,
                SendOutcome::Invalid => {
                    warn!(channel, bytes, "KCP 待发回调非法，丢弃");
                    self.queue.pop_front();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一条任意载荷；内容只用于断言顺序。
    fn payload(value: u8) -> Vec<u8> {
        vec![value; 16]
    }

    /// 测试里统一用这一组命令 / 请求 id。
    const CMD: u32 = 0x0F53;
    const REQ: u32 = 7;

    #[test]
    fn drain_sends_in_fifo_order_and_empties_queue() {
        let mut queue = KcpPushQueue::new();
        queue.push(2515, CMD, REQ, payload(1)).expect("push write");
        queue.push(2515, CMD, REQ, payload(2)).expect("push close");

        let mut seen = Vec::new();
        let stop = queue.drain(|channel, _request_id, bytes| {
            seen.push((channel, bytes[0]));
            SendOutcome::Accepted(bytes.len())
        });

        assert_eq!(stop, DrainStop::Drained);
        assert_eq!(seen, vec![(2515, 1), (2515, 2)]);
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn window_full_keeps_head_and_stops() {
        let mut queue = KcpPushQueue::new();
        queue.push(2515, CMD, REQ, payload(7)).expect("push");

        let mut attempts = 0;
        let stop = queue.drain(|_, _, _| {
            attempts += 1;
            SendOutcome::WindowFull
        });

        assert_eq!(stop, DrainStop::WindowFull);
        assert_eq!(attempts, 1);
        assert_eq!(queue.len(), 1, "窗口满时队头必须保留");

        // 下一轮窗口恢复后应原样发出同一条。
        let mut sent = Vec::new();
        let stop = queue.drain(|channel, _request_id, bytes| {
            sent.push((channel, bytes[0]));
            SendOutcome::Accepted(bytes.len())
        });
        assert_eq!(stop, DrainStop::Drained);
        assert_eq!(sent, vec![(2515, 7)]);
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn no_session_stops_and_keeps_entries_for_http_fallback() {
        let mut queue = KcpPushQueue::new();
        queue.push(2515, CMD, REQ, payload(3)).expect("push");
        queue.push(2515, CMD, REQ, payload(4)).expect("push");

        let stop = queue.drain(|_, _, _| SendOutcome::NoSession);

        assert_eq!(stop, DrainStop::NoSession);
        assert_eq!(queue.len(), 2, "无会话时条目必须留给调用方走 HTTP 回落");

        // 回落时按 FIFO 取走，命令 / 请求 id 必须原样带回。
        let first = queue.pop_front().expect("first");
        assert_eq!((first.0, first.1, first.2, first.3[0]), (2515, CMD, REQ, 3));
        let second = queue.pop_front().expect("second");
        assert_eq!(second.3[0], 4);
        assert!(queue.is_empty());
    }

    #[test]
    fn invalid_packet_is_dropped_and_drain_continues() {
        let mut queue = KcpPushQueue::new();
        queue.push(2515, CMD, REQ, payload(4)).expect("push bad");
        queue.push(2515, CMD, REQ, payload(5)).expect("push good");

        let mut calls = 0;
        let stop = queue.drain(|_, _, bytes| {
            calls += 1;
            if bytes[0] == 4 { SendOutcome::Invalid } else { SendOutcome::Accepted(bytes.len()) }
        });

        assert_eq!(stop, DrainStop::Drained);
        assert_eq!(calls, 2, "坏包丢弃后必须继续处理后面的包");
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn push_rejects_when_queue_is_full_and_returns_payload() {
        let mut queue = KcpPushQueue::new();
        for _ in 0..KCP_PUSH_MAX_QUEUED_PACKETS {
            queue.push(2515, CMD, REQ, payload(1)).expect("fill");
        }
        assert_eq!(queue.len(), KCP_PUSH_MAX_QUEUED_PACKETS);

        let rejected = queue.push(2515, CMD, REQ, payload(9)).expect_err("队列满必须拒收");
        assert_eq!(rejected[0], 9, "拒收时原数据必须还回调用方");
        assert_eq!(queue.len(), KCP_PUSH_MAX_QUEUED_PACKETS);
    }

    #[test]
    fn drain_forwards_request_id_from_queue_entry() {
        let mut queue = KcpPushQueue::new();
        queue.push(2515, CMD, 99, payload(1)).expect("push");

        let mut seen = Vec::new();
        let stop = queue.drain(|channel, request_id, bytes| {
            seen.push((channel, request_id, bytes.len()));
            SendOutcome::Accepted(bytes.len())
        });

        assert_eq!(stop, DrainStop::Drained);
        assert_eq!(seen, vec![(2515, 99, 16)], "request_id 必须原样交给发送闭包");
    }
}
