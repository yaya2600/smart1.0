//! 屏幕流：采集 → GPU 转换 → 编码（S4 起逐步接入）。
//!
//! 当前阶段（S4）只实现 Windows 主屏的 DXGI Desktop Duplication 采集。
//! 后续：
//! - S5：GPU 内 BGRA → NV12（`ID3D11VideoProcessor::VideoProcessorBlt`）；
//! - S6：Media Foundation 硬件 H.264 编码；
//! - S8：teamserver 2590 回调通道。
//!
//! 设计约束（用户已确认）：
//! - 只采主屏，多屏场景下副屏不采集；
//! - 不开独立 WebSocket，复用 Demon HTTP 回调；
//! - 截图链路（2510）保持不动，与本模块无关。

#[cfg(windows)]
pub mod dxgi_capture;

#[cfg(windows)]
pub use dxgi_capture::{
    CaptureOutcome, CapturedFrame, DXGI_ACQUIRE_TIMEOUT_MS, DxgiCapture, DxgiCaptureError,
};
