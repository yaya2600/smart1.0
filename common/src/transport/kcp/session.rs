//! KCP 会话装配层（第五刀）：把发送侧与接收侧拼成一个能直接读写 UDP 数据报的会话。
//!
//! 前四刀分别落好了段头、发送队列、ACK/重传、乱序缓存与窗口通告；本文件只管
//! 「谁调谁」：一个数据报进来先校验通道标识与连接号，再按命令字分发到发送侧
//! 或接收侧；一个 tick 出去时先同步本端窗口，再把发送侧的待发段编码成带通道
//! 标识的完整数据报。
//!
//! 数据报格式与 mux 对齐：[`TRANSPORT_LANE_KCP`] 一字节 + 加密封装（nonce +
//! 密文段 + 16 字节标签），总长不超 [`super::KCP_MTU_BYTES`]。生产路径通过
//! [`KcpSession::from_session_id`] 构造，自动用会话密钥派生 AES-256-GCM 密钥；
//! 只有单元测试会走 [`KcpSession::new_plaintext`] 的明文路径。
//!
//! 这里仍然不碰 socket、不读系统时钟：时间戳由调用方传入，单测可以把一整个
//! 往返压进几微秒。

use super::super::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_TAG_LEN};
use super::arq::KcpSender;
use super::arq_recv::{KcpRecvBuffer, KcpRecvOutcome};
use super::segment::{KCP_SEGMENT_HEADER_LEN, KcpCommand, KcpSegment};
use super::{KCP_RCV_WND, KcpCrypto, derive_conv};

/// 一条 KCP 连接的收发状态。
pub struct KcpSession {
    /// 发送侧：窗口、序号、待确认队列、RTO。
    pub sender: KcpSender,
    /// 接收侧：连续序号、乱序缓存、窗口通告。
    pub receiver: KcpRecvBuffer,
    /// 最近一次真正写进段头或窗口通告发出去的本端接收窗口，单位段。
    ///
    /// 只用来判断「窗口变了、但这一拍没有 Push 出网」时要不要补一条
    /// [`KcpCommand::WindowSize`]；它不是本端当前真实容量（真实值看
    /// [`KcpRecvBuffer::recv_wnd`]）。
    pub advertised_rcv_wnd: u16,
    /// 数据面 AEAD 密钥；`None` 仅用于单测的明文会话。
    crypto: Option<KcpCrypto>,
    /// 该会话所属的 agent_id；加密模式下写入并校验数据报明文头。
    agent_id: u32,
}

impl KcpSession {
    /// 按连接号新建明文会话；仅供本模块单元测试使用。
    #[cfg(test)]
    pub(crate) fn new_plaintext(conv: u32) -> Self {
        Self {
            sender: KcpSender::new(conv),
            receiver: KcpRecvBuffer::new(conv),
            advertised_rcv_wnd: KCP_RCV_WND,
            crypto: None,
            agent_id: 0,
        }
    }

    /// 按 agent 标识与会话密钥新建加密会话：conv 与数据面密钥都由会话密钥派生。
    pub fn from_session_id(agent_id: u32, session_id: &[u8]) -> Self {
        Self {
            sender: KcpSender::new(derive_conv(session_id)),
            receiver: KcpRecvBuffer::new(derive_conv(session_id)),
            advertised_rcv_wnd: KCP_RCV_WND,
            crypto: Some(KcpCrypto::derive(session_id)),
            agent_id,
        }
    }

    /// 把一段已编码的 KCP 段封装成可直接发送的数据报。
    fn wrap_body(&self, body: Vec<u8>) -> Option<Vec<u8>> {
        match &self.crypto {
            Some(crypto) => crypto.seal(self.agent_id, &body),
            None => {
                let mut datagram = Vec::with_capacity(TRANSPORT_LANE_TAG_LEN + body.len());
                datagram.push(TRANSPORT_LANE_KCP);
                datagram.extend_from_slice(&body);
                Some(datagram)
            }
        }
    }

    /// 编码一个段并按当前会话模式封装成数据报；载荷超限或 RNG 失败返回 `None`。
    fn encode_datagram(&self, segment: &KcpSegment, payload: &[u8]) -> Option<Vec<u8>> {
        let mut body = Vec::with_capacity(KCP_SEGMENT_HEADER_LEN + payload.len());
        segment.encode(payload, &mut body).ok()?;
        self.wrap_body(body)
    }

    /// 连接号，日志与抓包对拍时用。
    pub fn conv(&self) -> u32 {
        self.sender.conv
    }

    /// 当前平滑往返时延（SRTT），单位毫秒；尚未采到首个 ACK 样本时为 0。
    pub fn srtt_ms(&self) -> u32 {
        self.sender.rto.srtt
    }

    /// 把用户字节切段入队，返回本次被接受的字节数。
    ///
    /// 整条要么全部入队（返回 `bytes.len()`），要么整条拒收（返回 0）：窗口
    /// 装不下完整一条时不做半条入队。半条消息会让接收侧的重组一直等缺失的
    /// 后半段，表现成「对端永远收不到完整消息」。调用方在返回 0 时保留整条
    /// 原样，等窗口放开后重试。
    pub fn send(&mut self, bytes: &[u8], now_ms: u32) -> usize {
        self.sender.push_payload(bytes, now_ms)
    }

    /// 推进一个 tick，返回本 tick 要发出的完整数据报（已带通道标识）。
    ///
    /// 先把接收缓存的剩余容量同步给发送侧，保证本拍出去的每个段头通告的都是
    /// 真实窗口；随后由 [`KcpSender::update`] 按「快速重传 → 超时重传 → 首次
    /// 发送 → 窗口探测」出段，最后逐段编码。
    ///
    /// 如果本拍没有任何 Push 出网、而本端窗口相对上次通告已经变化（典型场景
    /// 是应用层刚 `recv` 取走一条消息），额外补一条 [`KcpCommand::WindowSize`]。
    /// 少了这一条，对端会一直按旧窗口限流；窗口从 0 涨回来时更会把链路卡到
    /// 超时，下载永远走不完。
    pub fn tick(&mut self, now_ms: u32) -> Vec<Vec<u8>> {
        let current = self.receiver.recv_wnd();
        self.sender.set_local_rcv_wnd(current);
        let outbound = self.sender.update(now_ms);
        let carries_push = outbound.iter().any(|item| item.segment.cmd == KcpCommand::Push);
        let mut datagrams: Vec<Vec<u8>> = Vec::new();
        let mut announced = carries_push;
        if current != self.advertised_rcv_wnd && !carries_push {
            let size = KcpSegment {
                conv: self.sender.conv,
                cmd: KcpCommand::WindowSize,
                frg: 0,
                wnd: current,
                ts: now_ms,
                // 两个序号字段对窗口通告无意义，固定 0；对端只读 `cmd` 与 `wnd`。
                sn: 0,
                una: 0,
            };
            if let Some(bytes) = self.encode_datagram(&size, &[]) {
                datagrams.push(bytes);
                announced = true;
            }
        }
        if announced {
            // Push 段头或刚补的窗口通告都把 `current` 带出去了，记账同步。
            self.advertised_rcv_wnd = current;
        }
        datagrams.extend(
            outbound
                .iter()
                .filter_map(|outbound| self.encode_datagram(&outbound.segment, &outbound.payload)),
        );
        datagrams
    }

    /// 取出一条完整消息；还没有完整消息时返回 `None`。
    ///
    /// 取走之后立刻同步一次本端窗口；真正把新窗口发出去的是下一次
    /// [`KcpSession::tick`]（这一拍没有 Push 时补一条窗口通告），否则对端
    /// 会一直按取走之前的旧窗口限流。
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

        // 加密会话先认证解密；失败时静默丢弃，不产生任何回包。
        let opened = match &self.crypto {
            Some(crypto) => match crypto.open(datagram) {
                Some((agent_id, body)) if agent_id == self.agent_id => Some(body),
                _ => return replies,
            },
            None => None,
        };
        let mut rest: &[u8] = match &opened {
            Some(body) => body.as_slice(),
            None => &datagram[TRANSPORT_LANE_TAG_LEN..],
        };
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
            if let Some(bytes) = self.encode_datagram(&ack, &[]) {
                // ACK 段头带着本次通告的窗口，记账后 tick 不必再补一条。
                self.advertised_rcv_wnd = ack.wnd;
                replies.push(bytes);
            }
        }
        if need_window_size {
            let wnd = self.receiver.recv_wnd();
            let size = KcpSegment {
                conv: self.sender.conv,
                cmd: KcpCommand::WindowSize,
                frg: 0,
                wnd,
                ts: now_ms,
                // 两个序号字段对窗口通告无意义，固定 0；对端只读 `cmd` 与 `wnd`。
                sn: 0,
                una: 0,
            };
            if let Some(bytes) = self.encode_datagram(&size, &[]) {
                self.advertised_rcv_wnd = wnd;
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
