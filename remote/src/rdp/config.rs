//! ironrdp 客户端协商配置的组装。
//!
//! 单独成文件的原因：`Config` 有 42 个字段且不实现 `Default`，逐项填全后体积远大于建连主流程，
//! 混在一起会让 `client.rs` 的主线（TCP → 协商 → TLS → CredSSP）难以一眼读完。
//!
//! 取向：单用户本机工具，只开 TLS + CredSSP，关标准 RDP 安全（明文 RC4）；
//! 音频播放与文本剪贴板由会话层按需挂载；不做远程程序（RAIL）、驱动器重定向、麦克风回传。

use ironrdp_connector::{BitmapConfig, Config, Credentials, DesktopSize};
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp_pdu::rdp::capability_sets::{
    MajorPlatformType, RailSupportLevel, client_codecs_capabilities,
};

use super::RdpConnectOptions;

/// 客户端名；服务端会话列表与事件日志里显示的就是它（[MS-RDPBCGR] 2.2.1.3.2 Client Core Data）。
pub(super) const CLIENT_NAME: &str = "SmartLink";
/// 客户端构建号；沿用 Windows XP SP3 / RDP 5+ 基线构建号 2600（与 FreeRDP/rdesktop 一致），
/// 避免部分 Windows RDS 组件因 `clientBuild == 0` 跳过扩展虚拟通道初始化。
const CLIENT_BUILD: u32 = 2600;
/// 期望色深（位/像素）；32 位真彩是 RDP 标准上限，服务端会按自身能力下调。
const COLOR_DEPTH: u32 = 32;
/// 桌面缩放百分比；`100` 表示按物理像素出图，避免服务端按 DPI 放大后坐标错位。
const DESKTOP_SCALE_FACTOR: u32 = 100;
/// 键盘子类型；`0` 是标准 PC 键盘（[MS-RDPBCGR] 2.2.1.3.2）。
const KEYBOARD_SUBTYPE: u32 = 0;
/// 功能键数量；标准 101/104 键盘为 12 个。
const KEYBOARD_FUNCTIONAL_KEYS_COUNT: u32 = 12;
/// 键盘布局；`0` 交给服务端按会话默认布局处理，不硬编码某个区域。
const KEYBOARD_LAYOUT: u32 = 0;

/// 组装 ironrdp 客户端配置。
///
/// `width` / `height` 必须已经过 `frame::clamp_desktop_size` 夹取，本函数不重复校验。
pub(super) fn build_config(options: &RdpConnectOptions, width: u16, height: u16) -> Config {
    Config {
        desktop_size: DesktopSize { width, height },
        monitor_layout: None,
        desktop_scale_factor: DESKTOP_SCALE_FACTOR,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: options.username.clone(),
            password: options.password.clone(),
        },
        domain: options.domain.clone(),
        client_build: CLIENT_BUILD,
        client_name: CLIENT_NAME.to_owned(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: KEYBOARD_SUBTYPE,
        keyboard_functional_keys_count: KEYBOARD_FUNCTIONAL_KEYS_COUNT,
        keyboard_layout: KEYBOARD_LAYOUT,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: Some(BitmapConfig {
            lossy_compression: false,
            color_depth: COLOR_DEPTH,
            // 空编解码表会让客户端只通告位图能力：服务端于是退回 32bpp 裸位图，
            // 1050x676 一帧就是 2.8 MB，实测把帧率压到 1 fps。
            // `client_codecs_capabilities(&[])` 默认开出 RemoteFX（CODEC_ID_REMOTEFX），
            // 同时让 connector 补上 Surface Commands 与 FrameAcknowledge 能力，
            // 服务端才会走「扩展位图 + RFX 压缩」的快路径；解码由 ironrdp-session 内置完成。
            codecs: client_codecs_capabilities(&[]).unwrap_or_default(),
        }),
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        // 空 bitflags 即「不支持远程程序」，同时满足 `Rail::is_valid`（要么 SUPPORTED，要么为空）。
        rail_support_level: RailSupportLevel::empty(),
        platform: MajorPlatformType::WINDOWS,
        hardware_id: None,
        request_data: None,
        autologon: false,
        // 声音回放：客户端必须声明 AUDIO_PLAYBACK，否则服务端会按 NO_AUDIO_PLAYBACK 直接不推声。
        enable_audio_playback: true,
        enable_audio_capture: false,
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: true,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
    }
}
