//! 屏幕流：采集 → GPU 转换 → 编码（S4 起逐步接入）。
//!
//! 当前阶段（S4–S7）：DXGI 主屏采集 + GPU 内 BGRA → NV12 转换 +
//! MF H.264 编码（硬件优先，软件兜底）。
//! 后续：
//! - S8：teamserver 2590 回调通道；
//! - S10：master 侧 WebCodecs 解码与渲染。
//!
//! 设计约束（用户已确认）：
//! - 只采主屏，多屏场景下副屏不采集；
//! - 不开独立 WebSocket，复用 Demon HTTP 回调；
//! - 截图链路（2510）保持不动，与本模块无关。

#[cfg(windows)]
pub mod dxgi_capture;

#[cfg(windows)]
pub mod encoder;

#[cfg(windows)]
pub mod mf_encoder;

#[cfg(windows)]
pub mod mf_software_encoder;

#[cfg(windows)]
pub mod nv12_converter;

#[cfg(windows)]
pub use dxgi_capture::{
    CaptureOutcome, CapturedFrame, DXGI_ACQUIRE_TIMEOUT_MS, DxgiCapture, DxgiCaptureError,
};
#[cfg(windows)]
pub use encoder::ScreenEncoder;
#[cfg(windows)]
pub use mf_encoder::{
    DEFAULT_BITRATE_BPS, DEFAULT_FPS, EncodedPacket, MfEncoderConfig, MfEncoderError, MfH264Encoder,
};
#[cfg(windows)]
pub use mf_software_encoder::MfSoftwareH264Encoder;
#[cfg(windows)]
pub use nv12_converter::{Nv12Converter, Nv12ConverterError};

#[cfg(windows)]
pub mod stream;

#[cfg(windows)]
pub mod stream_idle;

#[cfg(windows)]
pub mod stream_rebuild;

#[cfg(windows)]
pub use stream::{ScreenStreamError, ScreenStreamer};
