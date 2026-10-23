//! GPU 内 BGRA → NV12 转换（S5）。
//!
//! 采集到的是 BGRA 桌面纹理，H.264 编码器要的是 NV12。
//! 转换走 `ID3D11VideoProcessor::VideoProcessorBlt`：输入输出都是显存里的纹理，
//! 全程不经过 CPU 可读内存，避免「显存 → 内存 → 显存」的来回拷贝。
//!
//! 调用约定：
//! - 必须使用 [`crate::screen::DxgiCapture::device`] 返回的同一个 D3D11 设备创建本转换器，
//!   否则跨设备的纹理无法作为输入；
//! - `Blt` 只是把命令提交进 GPU 队列，返回时像素未必算完；同一设备上下文上的后续
//!   GPU 操作（如编码器取纹理）由 D3D11 保证先后顺序，不需要额外同步。
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::TRUE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::{Error as WinError, Interface};

/// 传给视频处理器的名义帧率分子。
/// 输入输出同尺寸同帧率，取 30 只是给驱动一个合理的去隔行参考，不参与实际节流。
const NOMINAL_FPS: u32 = 30;

/// 视频处理器内容描述里的帧率分母（30/1 fps）。
const NOMINAL_FPS_DENOMINATOR: u32 = 1;

/// NV12 的色度平面宽高都是亮度平面的一半，宽高必须是偶数。
const NV12_ALIGNMENT: u32 = 2;

/// 视频处理器流索引：单路桌面画面固定用 0。
const STREAM_INDEX: u32 = 0;

/// 视频处理器创建时的码率转换索引，0 表示默认处理器。
const DEFAULT_RATE_CONVERSION_INDEX: u32 = 0;

/// 转换错误。
#[derive(Debug, thiserror::Error)]
pub enum Nv12ConverterError {
    /// 设备不支持视频处理接口，通常是驱动过旧或运行在基础显示适配器上。
    #[error("设备不支持 ID3D11VideoDevice / ID3D11VideoContext：{0}")]
    VideoInterface(#[source] WinError),

    /// 创建视频处理器枚举器失败。
    #[error("创建视频处理器枚举器失败：{0}")]
    EnumeratorCreation(#[source] WinError),

    /// 视频处理器不支持所需格式，无法完成 BGRA → NV12。
    #[error("视频处理器不支持 {format} 作为{role}")]
    FormatUnsupported {
        /// 格式名，例如 `BGRA8`。
        format: &'static str,
        /// 用途，取值 `输入` 或 `输出`。
        role: &'static str,
    },

    /// 创建视频处理器失败。
    #[error("创建视频处理器失败：{0}")]
    ProcessorCreation(#[source] WinError),

    /// 尺寸为 0、奇数或超出常规范围。
    #[error("转换尺寸非法：{width}x{height}（NV12 要求宽高为偶数且非 0）")]
    InvalidDimensions {
        /// 宽度，单位像素。
        width: u32,
        /// 高度，单位像素。
        height: u32,
    },

    /// 系统返回成功但没给出对象，属于驱动行为异常。
    #[error("系统未返回 {0}，视频处理器调用结果不完整")]
    Incomplete(&'static str),

    /// 创建 NV12 输出纹理失败（显存不足或格式不支持）。
    #[error("创建 NV12 输出纹理失败：{0}")]
    OutputTexture(#[source] WinError),

    /// 创建输出视图失败。
    #[error("创建视频处理器输出视图失败：{0}")]
    OutputView(#[source] WinError),

    /// 创建输入视图失败（源纹理格式或尺寸与处理器不匹配）。
    #[error("创建视频处理器输入视图失败：{0}")]
    InputView(#[source] WinError),

    /// 源纹理尺寸与转换器初始化时的尺寸不一致（例如切换了分辨率）。
    #[error(
        "源纹理尺寸 {source_width}x{source_height} 与转换器 {width}x{height} 不一致，需要重建转换器"
    )]
    DimensionMismatch {
        /// 源纹理宽度，单位像素。
        source_width: u32,
        /// 源纹理高度，单位像素。
        source_height: u32,
        /// 转换器初始化宽度，单位像素。
        width: u32,
        /// 转换器初始化高度，单位像素。
        height: u32,
    },

    /// GPU 转换命令提交失败。
    #[error("GPU 转换（VideoProcessorBlt）失败：{0}")]
    Blt(#[source] WinError),
}

/// BGRA → NV12 的 GPU 转换器。
///
/// 内部持有一张可复用的 NV12 输出纹理。每帧转换后，编码器直接读取这张纹理；
/// 因此同一帧必须等编码器取完再转换下一帧，不能多帧共用同一张输出纹理。
pub struct Nv12Converter {
    /// 视频设备接口，负责创建输入视图。
    video_device: ID3D11VideoDevice,
    /// 视频上下文接口，负责提交转换命令。
    video_context: ID3D11VideoContext,
    /// 视频处理器枚举器，创建视图时需要一并传入。
    enumerator: ID3D11VideoProcessorEnumerator,
    /// 实际的色彩转换处理器。
    processor: ID3D11VideoProcessor,
    /// NV12 输出纹理，编码器的输入。
    output: ID3D11Texture2D,
    /// 输出纹理对应的视频处理器视图。
    output_view: ID3D11VideoProcessorOutputView,
    /// 输出宽度，单位像素。
    width: u32,
    /// 输出高度，单位像素。
    height: u32,
}

impl Nv12Converter {
    /// 用采集器的设备创建转换器。
    ///
    /// `width` / `height` 取自 [`crate::screen::DxgiCapture::width`] 等方法；
    /// 显示器分辨率变化后必须重建。
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<Self, Nv12ConverterError> {
        if width == 0 || height == 0 || width % NV12_ALIGNMENT != 0 || height % NV12_ALIGNMENT != 0
        {
            return Err(Nv12ConverterError::InvalidDimensions { width, height });
        }

        // SAFETY: 设备与上下文由调用方保证有效；接口转换只做 QueryInterface。
        unsafe {
            let video_device: ID3D11VideoDevice =
                device.cast().map_err(Nv12ConverterError::VideoInterface)?;
            let video_context: ID3D11VideoContext =
                context.cast().map_err(Nv12ConverterError::VideoInterface)?;

            // 输入输出同尺寸、同帧率、逐行扫描：桌面画面不存在隔行与缩放。
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: NOMINAL_FPS,
                    Denominator: NOMINAL_FPS_DENOMINATOR,
                },
                InputWidth: width,
                InputHeight: height,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: NOMINAL_FPS,
                    Denominator: NOMINAL_FPS_DENOMINATOR,
                },
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = video_device
                .CreateVideoProcessorEnumerator(&content)
                .map_err(Nv12ConverterError::EnumeratorCreation)?;

            // 驱动明确回报不支持时必须提前失败，否则 Blt 只会返回一个含糊的 HRESULT。
            let input_mask = enumerator
                .CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)
                .map_err(Nv12ConverterError::EnumeratorCreation)?;
            if input_mask & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0 {
                return Err(Nv12ConverterError::FormatUnsupported {
                    format: "BGRA8",
                    role: "输入",
                });
            }
            let output_mask = enumerator
                .CheckVideoProcessorFormat(DXGI_FORMAT_NV12)
                .map_err(Nv12ConverterError::EnumeratorCreation)?;
            if output_mask & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0 {
                return Err(Nv12ConverterError::FormatUnsupported {
                    format: "NV12", role: "输出"
                });
            }

            let processor = video_device
                .CreateVideoProcessor(&enumerator, DEFAULT_RATE_CONVERSION_INDEX)
                .map_err(Nv12ConverterError::ProcessorCreation)?;

            // NV12 纹理只作为 Blt 的输出和编码器输入，不需要 CPU 访问。
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut output: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut output))
                .map_err(Nv12ConverterError::OutputTexture)?;
            let output = output.ok_or(Nv12ConverterError::Incomplete("ID3D11Texture2D"))?;

            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
            video_device
                .CreateVideoProcessorOutputView(
                    &output,
                    &enumerator,
                    &output_desc,
                    Some(&mut output_view),
                )
                .map_err(Nv12ConverterError::OutputView)?;
            let output_view = output_view
                .ok_or(Nv12ConverterError::Incomplete("ID3D11VideoProcessorOutputView"))?;

            // 桌面帧是整帧逐行扫描，明确告诉处理器，避免驱动按默认隔行处理。
            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                STREAM_INDEX,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );

            tracing::info!(width, height, "NV12 转换器已就绪（GPU 内完成 BGRA→NV12）");

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                output,
                output_view,
                width,
                height,
            })
        }
    }

    /// 把一帧 BGRA 桌面纹理转换成 NV12，写进内部输出纹理。
    ///
    /// 返回时 GPU 命令已提交；随后在同一设备上发起的编码操作天然排在它后面。
    pub fn convert(&mut self, source: &ID3D11Texture2D) -> Result<(), Nv12ConverterError> {
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: source 是调用方传入的有效纹理，指针指向栈上结构体。
        unsafe { source.GetDesc(&mut source_desc) };
        if source_desc.Width != self.width || source_desc.Height != self.height {
            return Err(Nv12ConverterError::DimensionMismatch {
                source_width: source_desc.Width,
                source_height: source_desc.Height,
                width: self.width,
                height: self.height,
            });
        }

        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
            },
        };
        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        // SAFETY: 源纹理与枚举器都有效，描述结构指向栈上数据。
        unsafe {
            self.video_device
                .CreateVideoProcessorInputView(
                    source,
                    &self.enumerator,
                    &input_desc,
                    Some(&mut input_view),
                )
                .map_err(Nv12ConverterError::InputView)?;
        }
        let input_view =
            input_view.ok_or(Nv12ConverterError::Incomplete("ID3D11VideoProcessorInputView"))?;

        // 用数组持有流结构：Blt 的签名要 `&[D3D11_VIDEO_PROCESSOR_STREAM]`（按值传入），
        // 数组在调用后仍然存活，才能手动回收 pInputSurface 里的 COM 引用。
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM::default()];
        streams[0].Enable = TRUE;
        streams[0].OutputIndex = 0;
        streams[0].InputFrameOrField = 0;
        // `pInputSurface` 在 windows crate 里是 ManuallyDrop，语义是"借用指针"，
        // 结构体不会替我们 Release。这里放的是拥有所有权的输入视图，
        // 所以 Blt 返回后必须手动 drop，否则每帧泄漏一个 COM 引用。
        streams[0].pInputSurface = ManuallyDrop::new(Some(input_view));

        // SAFETY: 处理器、输出视图与流描述均有效；Blt 只读取本次调用期间的指针。
        let blt_result = unsafe {
            self.video_context.VideoProcessorBlt(&self.processor, &self.output_view, 0, &streams)
        };
        // SAFETY: Blt 已返回，不会再访问 pInputSurface。
        unsafe { ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        blt_result.map_err(Nv12ConverterError::Blt)
    }

    /// 转换得到的 NV12 纹理，交给编码器使用。
    pub fn output_texture(&self) -> &ID3D11Texture2D {
        &self.output
    }

    /// 输出宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 输出高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }
}
