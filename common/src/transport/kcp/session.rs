//! KCP 会话装配层（第五刀）：把发送侧与接收侧拼成一个能直接读写 UDP 数据报的会话。
//!
//! 前四刀分别落好了段头、发送队列、ACK/重传、乱序缓存与窗口通告；本文件只管
//! 「谁调谁」：一个数据报进来先校验通道标识与连接号，再按命令字分发到发送侧
//! 或接收侧；一个 tick 出去时先同步本端窗口，再把发送侧的待发段编码成带通道
//! 标识的完整数据报。
//!
//! 数据报格式与 mux 对齐：[`TRANSPORT_LANE_KCP`] 一字节 + 段头 + 载荷，总长不超
//! [`super::KCP_MTU_BYTES`]。因此 [`KcpSession`] 的输入输出都是「可以直接交给
//! socket」的字节，调用方不需要再拼标识。
//!
//! 这里仍然不碰 socket、不读系统时钟：时间戳由调用方传入，单测可以把一整个
//! 往返压进几微秒。

use super::super::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_TAG_LEN};
use super::arq::KcpSender;
use super::arq_flush::KcpOutbound;
use super::arq_recv::{KcpRecvBuffer, KcpRecvOutcome};
use super::derive_conv;
use super::segment::{KCP_SEGMENT_HEADER_LEN, KcpCommand, KcpSegment};

/// 一条 KCP 连接的收发状态。
pub struct KcpSession {
    /// 发送侧：窗口、序号、待确认队列、RTO。
    pub sender: KcpSender,
    /// 接收侧：连续序号、乱序缓存、窗口通告。
    pub receiver: KcpRecvBuffer,
}

impl KcpSession {
    /// 按连接号新建会话，收发两侧都必须用同一个 conv。
    pub fn new(conv: u32) -> Self {
        Self { sender: KcpSender::new(conv), receiver: KcpRecvBuffer::new(conv) }
    }

    /// 按会话标识新建：conv 走 [`derive_conv`]，与握手侧派生出同一个值。
    pub fn from_session_id(session_id: &[u8]) -> Self {
        Self::new(derive_conv(session_id))
    }

    /// 连接号，日志与抓包对拍时用。
    pub fn conv(&self) -> u32 {
        self.sender.conv
    }

    /// 把用户字节切段入队，返回本次被接受的字节数。
    ///
    /// 返回值小于 `bytes.len()` 说明窗口满了：调用方保留剩余字节，等下一个
    /// tick 的 ACK 把窗口放开再重试。这里不缓存未被接受的部分，避免同一份
    /// 数据在调用方与发送队列里各存一份。
    pub fn send(&mut self, bytes: &[u8], now_ms: u32) -> usize {
        self.sender.push_payload(bytes, now_ms)
    }

    /// 推进一个 tick，返回本 tick 要发出的完整数据报（已带通道标识）。
    ///
    /// 先把接收缓存的剩余容量同步给发送侧，保证本拍出去的每个段头通告的都是
    /// 真实窗口；随后由 [`KcpSender::update`] 按「快速重传 → 超时重传 → 首次
    /// 发送 → 窗口探测」出段，最后逐段编码。
    pub fn tick(&mut self, now_ms: u32) -> Vec<Vec<u8>> {
        self.sender.set_local_rcv_wnd(self.receiver.recv_wnd());
        let outbound = self.sender.update(now_ms);
        outbound.iter().filter_map(encode_outbound).collect()
    }

    /// 取出一条完整消息；还没有完整消息时返回 `None`。
    ///
    /// 取走之后立刻同步一次本端窗口：缓存腾出的位置要尽快通告给对端，
    /// 否则对端会一直按取走之前的旧窗口限流。
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        let message = self.receiver.recv()?;
        self.sender.set_local_rcv_wnd(self.receiver.recv_wnd());
        Some(message)
    }

    /// 处理一个到达的数据报，返回需要立刻回给对端的数据报（ACK / 窗口通告）。
    ///
    /// 通道标识或连接号对不上直接丢弃，不报错也不回包：同一条 socket 上还有
    /// 屏幕帧，协议错误只应计一次数，不该干扰数据面。一个数据报里可能并排多
    /// 个段（当前发送侧不会这么打，但解析按标准行为做），循环拆完为止。
    ///
    /// 回包策略：整个数据报最多一条 ACK、最多一条窗口通告。逐段回 ACK 会在
    /// 对端批量发送时把回程打爆，而累计确认只要最后一条就够。
    pub fn on_datagram(&mut self, datagram: &[u8], now_ms: u32) -> Vec<Vec<u8>> {
        let mut replies = Vec::new();
        if datagram.first().copied() != Some(TRANSPORT_LANE_KCP) {
            return replies;
        }

        let mut rest = &datagram[TRANSPORT_LANE_TAG_LEN..];
        let mut need_ack = false;
        let mut need_window_size = false;

        while rest.len() >= KCP_SEGMENT_HEADER_LEN {
            let (segment, payload) = match KcpSegment::decode(rest) {
                Ok(parsed) => parsed,
                // 坏字节到此为止：后面即使还有合法段也无从对齐，整包丢弃。
                Err(_) => break,
            };
            rest = &rest[KCP_SEGMENT_HEADER_LEN + payload.len()..];
            if segment.conv != self.sender.conv {
                continue;
            }

            match segment.cmd {
                KcpCommand::Push => {
                    self.sender.observe_peer_segment(&segment);
                    match self.receiver.input(&segment, payload) {
                        // 重复段也回 ACK：对端的 ACK 可能在回程丢了，它只会
                        // 重发同一段。不回等于让它一直等到超时。
                        KcpRecvOutcome::InOrder
                        | KcpRecvOutcome::OutOfOrder
                        | KcpRecvOutcome::Duplicate => need_ack = true,
                        // 窗口外的段收不下，回了 ACK 会让对端误以为数据已到；
                        // 非数据段在接收侧本来就不处理。
                        KcpRecvOutcome::OutOfWindow | KcpRecvOutcome::Ignored => {}
                    }
                }
                KcpCommand::Ack => {
                    self.sender.input_ack_wnd(segment.sn, segment.wnd, now_ms);
                }
                KcpCommand::WindowAsk => {
                    // 对端窗口为 0 时来要通告：顺手刷新它的窗口，然后回一个
                    // 带当前剩余容量的 WindowSize。
                    self.sender.observe_peer_segment(&segment);
                    need_window_size = true;
                }
                KcpCommand::WindowSize => self.sender.observe_peer_segment(&segment),
            }
        }

        if need_ack {
            let ack = self.receiver.build_ack(self.sender.snd_una, now_ms);
            if let Some(bytes) = encode_segment(&ack, &[]) {
                replies.push(bytes);
            }
        }
        if need_window_size {
            let size = KcpSegment {
                conv: self.sender.conv,
                cmd: KcpCommand::WindowSize,
                frg: 0,
                wnd: self.receiver.recv_wnd(),
                ts: now_ms,
                // 两个序号字段对窗口通告无意义，固定 0；对端只读 `cmd` 与 `wnd`。
                sn: 0,
                una: 0,
            };
            if let Some(bytes) = encode_segment(&size, &[]) {
                replies.push(bytes);
            }
        }
        replies
    }

    /// 队头段是否已超过死链阈值，调用方据此关闭连接。
    pub fn is_dead_link(&self, now_ms: u32) -> bool {
        self.sender.is_dead_link(now_ms)
    }

    /// 还能再入队多少段；窗口满或对端通告 0 时返回 0。
    pub fn available_window(&self) -> usize {
        self.sender.available_window()
    }
}

/// 把一个待发段编码成完整数据报：通道标识 + 段头 + 载荷。
fn encode_outbound(outbound: &KcpOutbound) -> Option<Vec<u8>> {
    encode_segment(&outbound.segment, &outbound.payload)
}

/// 编码单个段；载荷超过 MSS 时返回 `None`（正常路径不可能触发）。
fn encode_segment(segment: &KcpSegment, payload: &[u8]) -> Option<Vec<u8>> {
    let mut bytes =
        Vec::with_capacity(TRANSPORT_LANE_TAG_LEN + KCP_SEGMENT_HEADER_LEN + payload.len());
    bytes.push(TRANSPORT_LANE_KCP);
    segment.encode(payload, &mut bytes).ok()?;
    Some(bytes)
}
