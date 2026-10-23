//! 统一编码器入口：先硬件、后软件自动降级（S7）。
//!
//! 上层（S8 帧通道、探针）只依赖 `ScreenEncoder`，不直接判断机器有没有
//! 硬件编码器。选择规则：
//! 1. 先尝试 S6 的硬件编码器（NV12 显存直读，CPU 开销最低）；
//! 2. 硬件枚举为空、或类型协商失败时，自动切换到 S7 的软件编码器；
//! 3. 两条路径都失败才返回错误，并在错误里同时保留硬/软件两侧的原因。
//!
//! 降级只发生一次（构造时）。运行中如果硬件编码器出错，应由上层重建整条
//! 采集链路，而不是在本模块内部热切换——设备、纹理尺寸和编码器状态是
//! 一体的，热切换容易把半帧送进新编码器。
#![allow(unsafe_code)]

use std::time::Duration;

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};

use super::mf_encoder::{EncodedPacket, MfEncoderConfig, MfEncoderError, MfH264Encoder};
use super::mf_software_encoder::MfSoftwareH264Encoder;

/// 屏幕编码器：硬件优先，软件兜底。
pub enum ScreenEncoder {
    /// 硬件编码器（S6）：NV12 纹理直接进 MFT，像素不过 CPU。
    Hardware(MfH264Encoder),
    /// 软件编码器（S7）：NV12 回读到 CPU 后编码，兼容没有硬件编码的机器。
    Software(MfSoftwareH264Encoder),
}

impl ScreenEncoder {
    /// 创建编码器：硬件可用就用硬件，否则自动降级到软件。
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
    ) -> Result<Self, MfEncoderError> {
        match MfH264Encoder::new(device, config) {
            Ok(encoder) => Ok(Self::Hardware(encoder)),
            Err(hardware_error) => {
                tracing::warn!(
                    %hardware_error,
                    "硬件 H.264 编码器不可用，改用软件编码器兜底"
                );
                match MfSoftwareH264Encoder::new(device, context, config) {
                    Ok(encoder) => Ok(Self::Software(encoder)),
                    Err(software_error) => Err(MfEncoderError::NoUsableEncoder {
                        last_error: format!("硬件: {hardware_error}；软件: {software_error}"),
                    }),
                }
            }
        }
    }

    /// 强制创建软件编码器。
    ///
    /// 只给探针和排障使用：正常业务请用 `new()`，让程序自动选择路径。
    pub fn new_software(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
    ) -> Result<Self, MfEncoderError> {
        MfSoftwareH264Encoder::new(device, context, config).map(Self::Software)
    }

    /// 当前是否走硬件路径。
    pub fn is_hardware(&self) -> bool {
        matches!(self, Self::Hardware(_))
    }

    /// 编码器上报的名称（硬件驱动名或软件 MFT 名）。
    pub fn encoder_name(&self) -> &str {
        match self {
            Self::Hardware(encoder) => encoder.encoder_name(),
            Self::Software(encoder) => encoder.encoder_name(),
        }
    }

    /// 实际使用的 H.264 Profile 数值。
    pub fn profile(&self) -> u32 {
        match self {
            Self::Hardware(encoder) => encoder.profile(),
            Self::Software(encoder) => encoder.profile(),
        }
    }

    /// 输出类型携带的 SPS/PPS 字节数；为 0 表示参数集随码流内联。
    pub fn sequence_header_len(&self) -> usize {
        match self {
            Self::Hardware(encoder) => encoder.sequence_header_len(),
            Self::Software(encoder) => encoder.sequence_header_len(),
        }
    }

    /// 编码器是否准备好接收下一帧。
    pub fn needs_input(&self) -> bool {
        match self {
            Self::Hardware(encoder) => encoder.needs_input(),
            Self::Software(encoder) => encoder.needs_input(),
        }
    }

    /// 请求下一个提交的帧编码成关键帧。
    pub fn request_keyframe(&mut self) {
        match self {
            Self::Hardware(encoder) => encoder.request_keyframe(),
            Self::Software(encoder) => encoder.request_keyframe(),
        }
    }

    /// 已提交帧数。
    pub fn frames_submitted(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.frames_submitted(),
            Self::Software(encoder) => encoder.frames_submitted(),
        }
    }

    /// 已产出码流段数。
    pub fn packets_emitted(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.packets_emitted(),
            Self::Software(encoder) => encoder.packets_emitted(),
        }
    }

    /// 累计 GPU→CPU 回读耗时；硬件路径恒为 0。
    pub fn copy_back_elapsed(&self) -> Duration {
        match self {
            Self::Hardware(_) => Duration::ZERO,
            Self::Software(encoder) => encoder.copy_back_elapsed(),
        }
    }

    /// 送一帧 NV12 纹理。
    ///
    /// `Ok(false)` 表示编码器暂时不收，调用方应保留该帧稍后重试。
    pub fn try_submit(
        &mut self,
        texture: &ID3D11Texture2D,
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        match self {
            Self::Hardware(encoder) => encoder.try_submit(texture, timestamp_100ns),
            Self::Software(encoder) => encoder.try_submit(texture, timestamp_100ns),
        }
    }

    /// 取走已编码码流。
    pub fn poll(&mut self, wait: Duration) -> Result<Vec<EncodedPacket>, MfEncoderError> {
        match self {
            Self::Hardware(encoder) => encoder.poll(wait),
            Self::Software(encoder) => encoder.poll(wait),
        }
    }
}
