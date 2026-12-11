//! 设备重定向（RDPDR）空设备伴生静态通道。
//!
//! 为什么在“不映射本机磁盘/打印机”的前提下仍必须挂 `rdpdr`：
//! Windows 远程桌面服务（`UmRdpService`）把设备重定向与音频重定向绑在同一条用户态
//! 重定向管线上（参见 `[MS-RDPEA]` / `[MS-RDPEFS]` 及 FreeRDP / IronRDP 客户端实践）。
//! 客户端若不宣告并完成 `rdpdr` 静态通道初始化（即便设备列表为空），Windows 10/11/Server
//! 会静默扣住全部 `rdpsnd` 音频协商与推流包，表现就是「mstsc 同机有声，自研客户端零音频包」。
//!
//! 本模块只实现 `[MS-RDPEFS]` 1.3.1.1 的最小无设备握手序列：
//! 1. 收到 `DR_CORE_SERVER_ANNOUNCE_REQ` → 回 `DR_CORE_CLIENT_ANNOUNCE_RSP` + `DR_CORE_CLIENT_NAME_REQ`；
//! 2. 收到 `DR_CORE_CAPABILITY_REQ` → 回只含 `CAP_GENERAL_TYPE` 的 `DR_CORE_CAPABILITY_RSP`；
//! 3. 收到 `DR_CORE_SERVER_CLIENTID_CONFIRM` → 回零设备 `DR_CORE_DEVICELIST_ANNOUNCE_REQ`；
//! 4. 收到 `DR_CORE_USER_LOGGEDON` → 记录日志，不再暴露任何本机磁盘或设备。

use ironrdp_core::impl_as_any;
use ironrdp_pdu::PduResult;
use ironrdp_pdu::gcc::{ChannelName, ChannelOptions};
use ironrdp_svc::{CompressionCondition, SvcClientProcessor, SvcMessage, SvcProcessor};
use tracing::{debug, info};

use crate::remote::REMOTE_LOG_TARGET;

/// `[MS-RDPEFS]` 2.2.1.1 核心组件标识 `RDPDR_CTYP_CORE`（ASCII `"rD"`）。
const COMPONENT_CORE: u16 = 0x4472;
/// `[MS-RDPEFS]` 2.2.1.1 服务端宣告请求 `PAKID_CORE_SERVER_ANNOUNCE`。
const PAKID_CORE_SERVER_ANNOUNCE: u16 = 0x496E;
/// `[MS-RDPEFS]` 2.2.1.1 客户端宣告应答 / 服务端 ID 确认 `PAKID_CORE_CLIENTID_CONFIRM`。
const PAKID_CORE_CLIENTID_CONFIRM: u16 = 0x4343;
/// `[MS-RDPEFS]` 2.2.1.1 客户端计算机名请求 `PAKID_CORE_CLIENT_NAME`。
const PAKID_CORE_CLIENT_NAME: u16 = 0x434E;
/// `[MS-RDPEFS]` 2.2.1.1 客户端设备列表宣告 `PAKID_CORE_DEVICELIST_ANNOUNCE`。
const PAKID_CORE_DEVICELIST_ANNOUNCE: u16 = 0x4441;
/// `[MS-RDPEFS]` 2.2.1.1 服务端核心能力请求 `PAKID_CORE_SERVER_CAPABILITY`。
const PAKID_CORE_SERVER_CAPABILITY: u16 = 0x5350;
/// `[MS-RDPEFS]` 2.2.1.1 客户端核心能力应答 `PAKID_CORE_CLIENT_CAPABILITY`。
const PAKID_CORE_CLIENT_CAPABILITY: u16 = 0x4350;
/// `[MS-RDPEFS]` 2.2.1.1 服务端用户登录完成通知 `PAKID_CORE_USER_LOGGEDON`。
const PAKID_CORE_USER_LOGGEDON: u16 = 0x554C;

/// `[MS-RDPEFS]` 2.2.2.3 协议主版本号（固定为 1）。
const RDPDR_VERSION_MAJOR: u16 = 0x0001;
/// `[MS-RDPEFS]` 2.2.2.3 客户端支持的协议次版本号（0x000C = RDP 6.1+ / Win7+）。
const RDPDR_VERSION_MINOR_12: u16 = 0x000C;
/// `[MS-RDPEFS]` 2.2.2.4 计算机名采用 UTF-16LE 编码标志。
const CLIENT_NAME_UNICODE_FLAG: u32 = 0x0000_0001;
/// `[MS-RDPEFS]` 2.2.2.4 CodePage 字段（规范要求固定填 0）。
const CLIENT_NAME_CODE_PAGE: u32 = 0;

/// `[MS-RDPEFS]` 2.2.1.2 通用能力集类型 `CAP_GENERAL_TYPE`。
const CAP_GENERAL_TYPE: u16 = 0x0001;
/// `[MS-RDPEFS]` 2.2.2.7.1 通用能力集版本 `GENERAL_CAPABILITY_VERSION_02`。
const GENERAL_CAPABILITY_VERSION_02: u32 = 0x0000_0002;
/// 通用能力项总字节数 = 8 字节头（capType + len + version）+ 36 字节 `GENERAL_CAPS_SET` 体。
const GENERAL_CAPABILITY_LENGTH: u16 = 44;
/// `[MS-RDPEFS]` 2.2.2.7.1 必填的 `ioCode1` 位掩码（`IRP_MJ_CREATE`..`IRP_MJ_LOCK_CONTROL`）。
const GENERAL_IO_CODE_1_REQUIRED: u32 = 0x0000_3FFF;
/// `[MS-RDPEFS]` 2.2.2.7.1 扩展 PDU 位掩码：`DEVICE_REMOVE | CLIENT_DISPLAY_NAME | USER_LOGGEDON`。
const GENERAL_EXTENDED_PDU: u32 = 0x0000_0007;

/// 共享头长度：`component(u16) + packetId(u16)`。
const SHARED_HEADER_LEN: usize = 4;
/// `VersionAndIdPdu` 载荷总长度：4 字节头 + `versionMajor(u16) + versionMinor(u16) + clientId(u32)`。
const VERSION_AND_ID_PDU_LEN: usize = SHARED_HEADER_LEN + 8;

/// 无设备伴生 RDPDR 静态通道处理器。
///
/// 仅完成 Windows RDS 要求的最小设备重定向初始化握手，宣告 0 台重定向设备，
/// 从而解锁服务端对 `rdpsnd` / `AUDIO_PLAYBACK_DVC` 音频通道的协商与推流。
#[derive(Debug)]
pub(super) struct RdpdrCompanionChannel {
    /// 客户端主机名，填入 `DR_CORE_CLIENT_NAME_REQ`。
    computer_name: String,
    /// 本次握手协商出的协议次版本，供能力应答与服务端对齐。
    negotiated_minor: u16,
    /// 是否已发过零设备列表宣告，防止重复下发。
    device_list_announced: bool,
}

impl RdpdrCompanionChannel {
    /// `[MS-RDPEFS]` 静态虚拟通道名 `"rdpdr"`（8 字节 NUL 结尾）。
    pub(super) const NAME: ChannelName = ChannelName::from_static(b"rdpdr\0\0\0");

    /// 创建无设备伴生 RDPDR 通道。
    pub(super) fn new(computer_name: impl Into<String>) -> Self {
        Self {
            computer_name: computer_name.into(),
            negotiated_minor: RDPDR_VERSION_MINOR_12,
            device_list_announced: false,
        }
    }

    /// 构造 `DR_CORE_CLIENT_ANNOUNCE_RSP`（[MS-RDPEFS] 2.2.2.3）。
    fn encode_client_announce_reply(&self, client_id: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity(VERSION_AND_ID_PDU_LEN);
        buf.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        buf.extend_from_slice(&PAKID_CORE_CLIENTID_CONFIRM.to_le_bytes());
        buf.extend_from_slice(&RDPDR_VERSION_MAJOR.to_le_bytes());
        buf.extend_from_slice(&self.negotiated_minor.to_le_bytes());
        buf.extend_from_slice(&client_id.to_le_bytes());
        buf
    }

    /// 构造 `DR_CORE_CLIENT_NAME_REQ`（[MS-RDPEFS] 2.2.2.4，UTF-16LE + NUL 结尾）。
    fn encode_client_name_request(&self) -> Vec<u8> {
        let mut utf16_bytes = Vec::with_capacity((self.computer_name.len() + 1) * 2);
        for unit in self.computer_name.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        // 规范要求末尾包含 UTF-16 NUL 终止符并计入 ComputerNameLen。
        utf16_bytes.extend_from_slice(&0u16.to_le_bytes());

        let name_len = u32::try_from(utf16_bytes.len()).unwrap_or(u32::MAX);
        let mut buf = Vec::with_capacity(SHARED_HEADER_LEN + 12 + utf16_bytes.len());
        buf.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        buf.extend_from_slice(&PAKID_CORE_CLIENT_NAME.to_le_bytes());
        buf.extend_from_slice(&CLIENT_NAME_UNICODE_FLAG.to_le_bytes());
        buf.extend_from_slice(&CLIENT_NAME_CODE_PAGE.to_le_bytes());
        buf.extend_from_slice(&name_len.to_le_bytes());
        buf.extend_from_slice(&utf16_bytes);
        buf
    }

    /// 构造只含 `CAP_GENERAL_TYPE` 的 `DR_CORE_CAPABILITY_RSP`（[MS-RDPEFS] 2.2.2.8）。
    fn encode_client_capability_response(&self) -> Vec<u8> {
        let mut buf =
            Vec::with_capacity(SHARED_HEADER_LEN + 4 + usize::from(GENERAL_CAPABILITY_LENGTH));
        buf.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        buf.extend_from_slice(&PAKID_CORE_CLIENT_CAPABILITY.to_le_bytes());
        // numCapabilities = 1，padding = 0。
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        // CAPABILITY_HEADER（8 字节）。
        buf.extend_from_slice(&CAP_GENERAL_TYPE.to_le_bytes());
        buf.extend_from_slice(&GENERAL_CAPABILITY_LENGTH.to_le_bytes());
        buf.extend_from_slice(&GENERAL_CAPABILITY_VERSION_02.to_le_bytes());
        // GENERAL_CAPS_SET（36 字节）：osType, osVersion, major, minor, ioCode1, ioCode2,
        // extendedPDU, extraFlags1, extraFlags2, SpecialTypeDeviceCap。
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&RDPDR_VERSION_MAJOR.to_le_bytes());
        buf.extend_from_slice(&self.negotiated_minor.to_le_bytes());
        buf.extend_from_slice(&GENERAL_IO_CODE_1_REQUIRED.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&GENERAL_EXTENDED_PDU.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf
    }

    /// 构造零设备 `DR_CORE_DEVICELIST_ANNOUNCE_REQ`（[MS-RDPEFS] 2.2.2.9）。
    fn encode_empty_device_list_announce() -> Vec<u8> {
        let mut buf = Vec::with_capacity(SHARED_HEADER_LEN + 4);
        buf.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        buf.extend_from_slice(&PAKID_CORE_DEVICELIST_ANNOUNCE.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf
    }
}

impl_as_any!(RdpdrCompanionChannel);

impl SvcProcessor for RdpdrCompanionChannel {
    fn channel_name(&self) -> ChannelName {
        Self::NAME
    }

    fn compression_condition(&self) -> CompressionCondition {
        CompressionCondition::WhenRdpDataIsCompressed
    }

    fn channel_options(&self) -> ChannelOptions {
        ChannelOptions::INITIALIZED | ChannelOptions::ENCRYPT_RDP | ChannelOptions::COMPRESS_RDP
    }

    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        if payload.len() < SHARED_HEADER_LEN {
            debug!(
                target: REMOTE_LOG_TARGET,
                bytes = payload.len(),
                "RDP RDPDR 收到短包，忽略"
            );
            return Ok(Vec::new());
        }
        let component = u16::from_le_bytes([payload[0], payload[1]]);
        let packet_id = u16::from_le_bytes([payload[2], payload[3]]);
        if component != COMPONENT_CORE {
            debug!(
                target: REMOTE_LOG_TARGET,
                component,
                packet_id,
                "RDP RDPDR 忽略非核心组件报文"
            );
            return Ok(Vec::new());
        }

        match packet_id {
            PAKID_CORE_SERVER_ANNOUNCE => {
                if payload.len() < VERSION_AND_ID_PDU_LEN {
                    return Ok(Vec::new());
                }
                let server_major = u16::from_le_bytes([payload[4], payload[5]]);
                let server_minor = u16::from_le_bytes([payload[6], payload[7]]);
                let client_id =
                    u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
                self.negotiated_minor = server_minor.min(RDPDR_VERSION_MINOR_12);
                self.device_list_announced = false;
                info!(
                    target: REMOTE_LOG_TARGET,
                    server_major,
                    server_minor,
                    negotiated_minor = self.negotiated_minor,
                    client_id,
                    "RDP RDPDR 收到服务端宣告，回送客户端宣告与主机名"
                );
                Ok(vec![
                    SvcMessage::from(self.encode_client_announce_reply(client_id)),
                    SvcMessage::from(self.encode_client_name_request()),
                ])
            }
            PAKID_CORE_SERVER_CAPABILITY => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    bytes = payload.len(),
                    "RDP RDPDR 收到服务端核心能力请求，回送通用能力应答"
                );
                Ok(vec![SvcMessage::from(self.encode_client_capability_response())])
            }
            PAKID_CORE_CLIENTID_CONFIRM => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    "RDP RDPDR 收到服务端 ClientID 确认，宣告零设备完成初始化"
                );
                if self.device_list_announced {
                    return Ok(Vec::new());
                }
                self.device_list_announced = true;
                Ok(vec![SvcMessage::from(Self::encode_empty_device_list_announce())])
            }
            PAKID_CORE_USER_LOGGEDON => {
                info!(target: REMOTE_LOG_TARGET, "RDP RDPDR 收到用户登录完成通知");
                Ok(Vec::new())
            }
            other => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    packet_id = other,
                    bytes = payload.len(),
                    "RDP RDPDR 收到未处理报文，已安全忽略"
                );
                Ok(Vec::new())
            }
        }
    }
}

impl SvcClientProcessor for RdpdrCompanionChannel {}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_le_u16(slice: &[u8]) -> u16 {
        u16::from_le_bytes([slice[0], slice[1]])
    }

    fn decode_le_u32(slice: &[u8]) -> u32 {
        u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
    }

    #[test]
    fn channel_advertises_rdpdr_name_and_standard_options() {
        let channel = RdpdrCompanionChannel::new("SmartLink");
        assert_eq!(channel.channel_name(), RdpdrCompanionChannel::NAME);
        assert_eq!(channel.channel_name().as_str(), Some("rdpdr"));
        let opts = channel.channel_options();
        assert!(opts.contains(ChannelOptions::INITIALIZED));
        assert!(opts.contains(ChannelOptions::ENCRYPT_RDP));
        assert!(opts.contains(ChannelOptions::COMPRESS_RDP));
    }

    #[test]
    fn completes_deviceless_handshake_sequence() {
        let mut channel = RdpdrCompanionChannel::new("SmartLink");

        // 1. Server Announce Request → Client Announce Reply + Client Name Request。
        let mut server_announce = Vec::new();
        server_announce.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        server_announce.extend_from_slice(&PAKID_CORE_SERVER_ANNOUNCE.to_le_bytes());
        server_announce.extend_from_slice(&1u16.to_le_bytes());
        server_announce.extend_from_slice(&13u16.to_le_bytes());
        server_announce.extend_from_slice(&0x1234_5678u32.to_le_bytes());

        let replies = channel.process(&server_announce).expect("server announce 应成功");
        assert_eq!(replies.len(), 2, "应回复 ClientAnnounceReply + ClientNameRequest");
        let announce_reply = replies[0].encode_unframed_pdu().expect("编码 announce reply");
        assert_eq!(announce_reply.len(), VERSION_AND_ID_PDU_LEN);
        assert_eq!(decode_le_u16(&announce_reply[0..2]), COMPONENT_CORE);
        assert_eq!(decode_le_u16(&announce_reply[2..4]), PAKID_CORE_CLIENTID_CONFIRM);
        assert_eq!(decode_le_u16(&announce_reply[4..6]), RDPDR_VERSION_MAJOR);
        assert_eq!(decode_le_u16(&announce_reply[6..8]), RDPDR_VERSION_MINOR_12);
        assert_eq!(decode_le_u32(&announce_reply[8..12]), 0x1234_5678);

        let name_req = replies[1].encode_unframed_pdu().expect("编码 name req");
        assert_eq!(decode_le_u16(&name_req[0..2]), COMPONENT_CORE);
        assert_eq!(decode_le_u16(&name_req[2..4]), PAKID_CORE_CLIENT_NAME);
        assert_eq!(decode_le_u32(&name_req[4..8]), CLIENT_NAME_UNICODE_FLAG);
        // "SmartLink\0" = 10 个 UTF-16 码元 = 20 字节。
        assert_eq!(decode_le_u32(&name_req[12..16]), 20);
        assert_eq!(name_req.len(), 16 + 20);

        // 2. Server Core Capability Request → Client Core Capability Response。
        let mut server_caps = Vec::new();
        server_caps.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        server_caps.extend_from_slice(&PAKID_CORE_SERVER_CAPABILITY.to_le_bytes());
        server_caps.extend_from_slice(&0u16.to_le_bytes());
        server_caps.extend_from_slice(&0u16.to_le_bytes());
        let cap_replies = channel.process(&server_caps).expect("server caps 应成功");
        assert_eq!(cap_replies.len(), 1);
        let cap_rsp = cap_replies[0].encode_unframed_pdu().expect("编码 cap rsp");
        assert_eq!(decode_le_u16(&cap_rsp[0..2]), COMPONENT_CORE);
        assert_eq!(decode_le_u16(&cap_rsp[2..4]), PAKID_CORE_CLIENT_CAPABILITY);
        assert_eq!(decode_le_u16(&cap_rsp[4..6]), 1);
        assert_eq!(decode_le_u16(&cap_rsp[8..10]), CAP_GENERAL_TYPE);
        assert_eq!(decode_le_u16(&cap_rsp[10..12]), GENERAL_CAPABILITY_LENGTH);
        assert_eq!(cap_rsp.len(), 8 + usize::from(GENERAL_CAPABILITY_LENGTH));

        // 3. Server Client ID Confirm → 零设备 DeviceListAnnounce。
        let mut id_confirm = Vec::new();
        id_confirm.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        id_confirm.extend_from_slice(&PAKID_CORE_CLIENTID_CONFIRM.to_le_bytes());
        id_confirm.extend_from_slice(&1u16.to_le_bytes());
        id_confirm.extend_from_slice(&12u16.to_le_bytes());
        id_confirm.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        let confirm_replies = channel.process(&id_confirm).expect("client id confirm 应成功");
        assert_eq!(confirm_replies.len(), 1);
        let dev_list = confirm_replies[0].encode_unframed_pdu().expect("编码 device list");
        assert_eq!(decode_le_u16(&dev_list[0..2]), COMPONENT_CORE);
        assert_eq!(decode_le_u16(&dev_list[2..4]), PAKID_CORE_DEVICELIST_ANNOUNCE);
        assert_eq!(decode_le_u32(&dev_list[4..8]), 0, "不得暴露任何本机设备");

        // 4. User Logged On → 静默成功。
        let mut logged_on = Vec::new();
        logged_on.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
        logged_on.extend_from_slice(&PAKID_CORE_USER_LOGGEDON.to_le_bytes());
        assert!(channel.process(&logged_on).expect("user logged on 应成功").is_empty());
    }
}
