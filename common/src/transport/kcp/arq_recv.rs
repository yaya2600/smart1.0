//! KCP ARQ 接收侧（第三刀）：乱序缓存、连续推进、消息重组与窗口通告。
//!
//! 发送侧把一次用户写入切成若干段，`frg` 从片数减一递减到 0；本模块把乱序
//! 到达的段按序号排好，空洞补齐后才交给应用层，并按剩余缓存空间生成窗口
//! 通告，让发送侧收窄在途段数。
//!
//! 与发送侧一致：不碰 socket、不读系统时钟，时间戳全部由调用方传入。

use std::collections::VecDeque;

use super::KCP_RCV_WND;
use super::segment::{KcpCommand, KcpSegment};

/// 一次 [`KcpRecvBuffer::input`] 的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KcpRecvOutcome {
    /// 序号正好接上 `rcv_nxt`，已收下并按需推进连续区。
    InOrder,
    /// 序号在窗口内但前面还有空洞，已放进乱序缓存等补齐。
    OutOfOrder,
    /// 重复段：序号小于 `rcv_nxt`，或缓存里已有同号。
    Duplicate,
    /// 序号超出接收窗口，缓存装不下；对端必须先补空洞再发。
    OutOfWindow,
    /// 非数据段（ACK / 窗口探测 / 窗口通告），本模块不处理。
    Ignored,
}

/// 接收缓存中的一段，队列内按序号升序排列。
pub struct KcpRecvEntry {
    /// 段序号，入队后不再变化。
    pub sn: u32,
    /// 分片号：同一条消息内从片数减一递减到 0。
    pub frg: u8,
    /// 段载荷，长度不超过 [`super::KCP_MSS_BYTES`]。
    pub payload: Vec<u8>,
}

/// 接收侧 ARQ 状态：连续序号、消息边界与乱序缓存。
pub struct KcpRecvBuffer {
    /// 连接号，由 [`super::derive_conv`] 派生，收发两侧必须一致。
    pub conv: u32,
    /// 下一个期望收到的段序号；`sn < rcv_nxt` 的包一律按重复处理。
    pub rcv_nxt: u32,
    /// 下一条完整消息的首段序号。队头不是它时不能重组，否则会把缺了开头
    /// 的半条消息当成完整消息交出去。
    pub next_msg_sn: u32,
    /// 接收窗口，单位段；必须大于 0，否则任何段都进不来。
    pub window: u16,
    /// 已收下但还没被 [`KcpRecvBuffer::recv`] 取走的段，按序号升序。
    pub buf: VecDeque<KcpRecvEntry>,
}

impl KcpRecvBuffer {
    /// 新建接收侧状态：从序号 0 开始，窗口取 [`KCP_RCV_WND`]。
    pub fn new(conv: u32) -> Self {
        Self { conv, rcv_nxt: 0, next_msg_sn: 0, window: KCP_RCV_WND, buf: VecDeque::new() }
    }

    /// 收一个数据段。`payload` 取自 [`KcpSegment::decode`] 返回的载荷切片。
    ///
    /// 只接受 [`KcpCommand::Push`]；重复段、窗口外的段直接丢弃，不报错。窗口
    /// 判断按「距 `rcv_nxt` 的段数」算：窗口外的段即使收下也永远等不到空洞
    /// 补齐，只会白白占内存。
    pub fn input(&mut self, seg: &KcpSegment, payload: &[u8]) -> KcpRecvOutcome {
        if seg.cmd != KcpCommand::Push {
            return KcpRecvOutcome::Ignored;
        }
        if seg.sn < self.rcv_nxt {
            return KcpRecvOutcome::Duplicate;
        }
        let distance = seg.sn - self.rcv_nxt;
        if distance >= u32::from(self.window) {
            return KcpRecvOutcome::OutOfWindow;
        }
        if self.buf.iter().any(|entry| entry.sn == seg.sn) {
            return KcpRecvOutcome::Duplicate;
        }

        let insert_at =
            self.buf.iter().position(|entry| entry.sn > seg.sn).unwrap_or(self.buf.len());
        let in_order = seg.sn == self.rcv_nxt;
        self.buf.insert(
            insert_at,
            KcpRecvEntry { sn: seg.sn, frg: seg.frg, payload: payload.to_vec() },
        );

        // 从插入点向后推进连续区：补上空洞时，缓存里紧跟着的段一并计入，
        // 这样一次补洞可以把后面攒着的整串段都变成连续数据。
        let mut cursor = insert_at;
        while cursor < self.buf.len() && self.buf[cursor].sn == self.rcv_nxt {
            self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
            cursor += 1;
        }

        if in_order { KcpRecvOutcome::InOrder } else { KcpRecvOutcome::OutOfOrder }
    }

    /// 取出一条完整消息；还没有完整消息时返回 `None`。
    ///
    /// 重组规则：从队头起序号必须连续、`frg` 必须逐段递减，直到 `frg == 0`
    /// 的收尾段。任何一项对不上都返回 `None`，等缺口补齐后再试——宁可晚交
    /// 也不能把半条消息交给应用层。
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        let first = self.buf.front()?;
        if first.sn != self.next_msg_sn {
            return None;
        }

        let mut expected_sn = first.sn;
        let mut expected_frg = first.frg;
        let mut fragment_count = 0usize;
        let mut complete = false;
        for entry in &self.buf {
            if entry.sn != expected_sn || entry.frg != expected_frg {
                return None;
            }
            fragment_count += 1;
            if expected_frg == 0 {
                complete = true;
                break;
            }
            expected_frg -= 1;
            expected_sn = expected_sn.wrapping_add(1);
        }
        if !complete {
            return None;
        }

        let mut out = Vec::new();
        for _ in 0..fragment_count {
            let entry = self.buf.pop_front()?;
            self.next_msg_sn = entry.sn.wrapping_add(1);
            out.extend_from_slice(&entry.payload);
        }
        Some(out)
    }

    /// 当前还能接收多少段：总窗口减去缓存里尚未取走的段数。
    ///
    /// 回填到发出段的 `wnd` 字段与 [`KcpCommand::WindowSize`] 通告里，对端
    /// 据此收窄在途段数，避免把接收缓存打满。
    pub fn recv_wnd(&self) -> u16 {
        let buffered = u16::try_from(self.buf.len()).unwrap_or(u16::MAX);
        self.window.saturating_sub(buffered)
    }

    /// 造一个累计确认段：确认到 `rcv_nxt - 1`，并带上当前剩余窗口。
    ///
    /// 尚未收到任何数据时 `sn` 取 0：对端 `next_sn` 也是 0 时会直接忽略这条
    /// ACK，不会把不存在的段标成已确认。
    pub fn build_ack(&self, out_una: u32, ts: u32) -> KcpSegment {
        KcpSegment {
            conv: self.conv,
            cmd: KcpCommand::Ack,
            frg: 0,
            wnd: self.recv_wnd(),
            ts,
            sn: self.rcv_nxt.saturating_sub(1),
            una: out_una,
        }
    }
}
