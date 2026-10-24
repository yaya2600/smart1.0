//! 屏幕流：采集 → GPU 转换 → 编码（S4 起逐步接入）。
//!
//! 当前阶段（S4–S7）：DXGI 主屏采集 + GPU 内 BGRA → NV12 转换 +
//! MF H.264 编码（硬件优先，软件兜底）。
//! DXGI 不可用时按三级顺序降级：DXGI → WGC（Windows Graphics Capture）→ GDI。
//! WGC 从 DWM 拿 GPU 纹理，回读 1280×800 一帧约 6 ms；GDI BitBlt 实测
//! 约 160 ms，只作最后兜底。两条降级路径都把像素转成 CPU NV12 后送软件编码器。
//! 虚拟机上的 WARP 设备不支持 `ID3D11VideoDevice`，GPU 转换路径不可用。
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
pub mod gdi_capture;

#[cfg(windows)]
pub mod mf_encoder;

#[cfg(windows)]
pub mod mf_software_encoder;

#[cfg(windows)]
pub mod nv12_converter;

#[cfg(windows)]
pub mod nv12_cpu_converter;

#[cfg(windows)]
pub use dxgi_capture::{
    CaptureOutcome, CapturedFrame, DXGI_ACQUIRE_TIMEOUT_MS, DxgiCapture, DxgiCaptureError,
};
#[cfg(windows)]
pub use encoder::ScreenEncoder;
#[cfg(windows)]
pub use gdi_capture::{GdiCapture, GdiCaptureError, GdiFrame};
#[cfg(windows)]
pub use mf_encoder::{
    DEFAULT_BITRATE_BPS, DEFAULT_FPS, EncodedPacket, MfEncoderConfig, MfEncoderError, MfH264Encoder,
};
#[cfg(windows)]
pub use mf_software_encoder::MfSoftwareH264Encoder;
#[cfg(windows)]
pub use nv12_converter::{Nv12Converter, Nv12ConverterError};

#[cfg(windows)]
pub use nv12_cpu_converter::{Nv12CpuConverter, Nv12CpuError};

#[cfg(windows)]
pub use wgc_capture::{WgcCapture, WgcCaptureError, WgcFrame, WgcOutcome};

#[cfg(windows)]
pub mod wgc_capture;

#[cfg(windows)]
pub mod stream;

#[cfg(windows)]
pub mod stream_idle;

#[cfg(windows)]
pub mod stream_rebuild;

#[cfg(windows)]
pub mod stream_session;

#[cfg(windows)]
pub use stream::{ScreenStreamError, ScreenStreamer};
