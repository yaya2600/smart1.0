//! RDP 客户端后端（ironrdp 0.12）。
//!
//! 目录只按职责拆分，命令层看到的仍是 `remote::rdp::RdpConnection` 这一套类型：
//! - [`error`]：稳定错误码 + 中文原因，风格与 `remote::ssh::SshError` 保持一致；
//! - [`frame`]：桌面尺寸夹取与 RGBA 帧快照；
//! - [`client`]：对外无状态句柄（命令通道 + 帧通道 + 原子量）；
//! - `session`：独占 socket 的会话任务，驱动 ironrdp `ActiveStage` 收帧、写输入；
//! - `config`：ironrdp 协商配置（42 字段）的组装，只给 [`session`] 用，不对外暴露。
//! - [`frame_jpeg`]：RGBA 快照转 JPEG，供命令层按需编码回前端；
//! - [`pointer`]：远端指针状态（默认 / 隐藏 / 坐标 / 位图），供前端决定系统光标可见性与自绘。
//!
//! 当前状态：TCP 建连、RDP 协商、TLS 与 CredSSP、收帧、输入、缩放、断开
//! 全部接在 ironrdp `ActiveStage` 上；句柄与 socket 读写分离，可跨任务共享。

/// 声音输出（RDPSND）宿主侧桥接；只给会话任务与动态通道注册用。
mod audio;
pub mod client;
/// 文本与文件剪贴板（CLIPRDR）宿主侧桥接；只给会话任务用。
mod clipboard;
/// 文件剪贴板本地文件扫描、分块应答与远端文件暂存下载。
mod clipboard_files;
/// ironrdp 协商配置的组装细节；只给会话任务用，不对外暴露。
mod config;
/// 画面差异计算（给 AI 判定「变了没有」用）：纯像素比对，不依赖 AI 层。
pub mod diff;
/// DisplayControl 动态通道的注册；只给握手用，不对外暴露。
mod dvc;
pub mod error;
pub mod frame;
/// RGBA 快照转 JPEG 的纯 CPU 编码路径；命令层直接调用。
pub mod frame_jpeg;
/// 远端指针状态快照；会话层提炼，命令层原样转给前端。
pub mod pointer;
/// 无设备伴生设备重定向通道（RDPDR）：Windows RDS 要求其初始化后才开放 `rdpsnd` 音频。
mod rdpdr;
/// 独占 socket 的会话任务；只给 [`client`] 用，不对外暴露。
mod session;

pub use client::RdpConnection;
pub use clipboard::RdpClipboardPayload;
pub use error::{
    RDP_CLOSED, RDP_CONNECT_FAILED, RDP_INPUT_FAILED, RDP_IO_ERROR, RDP_NEGOTIATION_FAILED,
    RDP_PROTOCOL_ERROR, RDP_TLS_FAILED, RdpError,
};
pub use frame::{DirtyArea, FrameUpdate, RdpFrame, RectFormat, RectPayload};
pub use pointer::{RdpCursorBitmap, RdpPointer, RdpPointerKind};

use std::fmt;

/// 建立一条 RDP 连接所需的参数。
///
/// 单用户本机工具：不做证书链校验、不做 known_hosts 类指纹确认，
/// 目标地址由调用方直接给出，不经过任何资产库。
pub struct RdpConnectOptions {
    /// 目标主机名或 IP；允许带前后空格，建连前会被 trim。
    pub host: String,
    /// RDP 端口，默认 3389 由调用方填。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 登录密码；只进内存与 TLS 握手，不写日志。
    pub password: String,
    /// Windows 域；本机账号传 `None`。
    pub domain: Option<String>,
    /// 期望桌面宽度（像素），真实值会被 [`frame::clamp_desktop_size`] 夹取。
    pub width: u16,
    /// 期望桌面高度（像素），真实值会被 [`frame::clamp_desktop_size`] 夹取。
    pub height: u16,
}

impl fmt::Debug for RdpConnectOptions {
    /// 手写 Debug：密码一律渲染成 `***`，避免随 tracing 字段外泄。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RdpConnectOptions")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"***")
            .field("domain", &self.domain)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}
