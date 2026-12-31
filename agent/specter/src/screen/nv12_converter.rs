//! GPU 内 BGRA → NV12 转换（S5，含 S6 前置的色彩空间、旋转与 GPU 同步）。
//!
//! 采集到的是 BGRA 桌面纹理，H.264 编码器要的是 NV12。转换走
//! `ID3D11VideoProcessor::VideoProcessorBlt`：输入输出都是显存里的纹理，
//! 全程不经过 CPU 可读内存，避免「显存 → 内存 → 显存」的来回拷贝。
//!
//! 色彩空间：桌面复制得到的是 sRGB / 全范围（0–255）的 BGRA；
//! H.264 的 NV12 统一按 BT.709 矩阵、有限范围（16–235）输出。
//! 这样 master 侧 WebCodecs 解码时可以直接声明 `bt709 + limited`，
//! 不会出现画面发灰或高光被裁掉的问题。
//!
//! 旋转：`DXGI_OUTDUPL_DESC.Rotation` 只告诉你「画面需要转多少度」，
//! 复制出来的纹理本身仍是未旋转的。转换器用视频处理器的
//! `VideoProcessorSetStreamRotation` 在 GPU 内旋转，90°/270° 时输出宽高互换。
//!
//! GPU 同步：Blt 是异步提交，返回时像素未必算完；同时编码器可能还握着上一张
//! NV12 纹理。转换器按需维护独立 NV12 输出纹理池（初始 1 张、上限 12 张，
//! `RENDER_TARGET | SHADER_RESOURCE`，对齐旧 C++ FFmpeg hwframe 池约定），每个
//! 槽位带一个 D3D11 事件查询；复用槽位前先等它上一次的 Blt 真正完成，并由上层
//! 保证编码器已不再引用该纹理后再写入。
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::TRUE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CAPS,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_DEVICE_CAPS_RGB_RANGE_CONVERSION,
    D3D11_VIDEO_PROCESSOR_DEVICE_CAPS_YCbCr_MATRIX_CONVERSION,
    D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT,
    D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_ROTATION,
    D3D11_VIDEO_PROCESSOR_ROTATION_90, D3D11_VIDEO_PROCESSOR_ROTATION_180,
    D3D11_VIDEO_PROCESSOR_ROTATION_270, D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY,
    DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::{Error as WinError, Interface};

/// 传给视频处理器的名义帧率分子。
///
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

/// 初始预创建的 NV12 输出槽位数（独立 2D NV12 纹理张数）。
///
/// 本机 RX 580 实测初始 1 张即可维持 1080p60 零拷贝满帧（编码器在下一拍前
/// 就已完成上一帧）；若某拍编码器尚未完成，上层会调用 `grow_slot` 按需扩池。
/// 因此默认只分配 1 张，避免一开流就固定占 12 张纹理的显存。
pub(crate) const INITIAL_OUTPUT_SLOT_COUNT: usize = 1;

/// NV12 输出槽位上限，同时也是旧 C++ FFmpeg hwframe 池约定的 12 张。
///
/// 极端驱动/高延迟场景下异步 MFT 可能持有更多在途帧，按需扩到这里为止；
/// 达到上限仍无可用槽位才由上层判定槽位卡住并触发降级。
pub(crate) const MAX_OUTPUT_SLOT_COUNT: usize = 12;

/// 复用槽位前等待 GPU 完成的上限，单位毫秒。
///
/// 正常情况十几帧之后早已完成，这里只是防止驱动异常时无限挂起。
const FENCE_TIMEOUT_MS: u64 = 50;

/// 旧版 `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` 的 YCbCr 矩阵位：1 表示 BT.709。
const LEGACY_COLOR_MATRIX_BT709: u32 = 1 << 2;

/// 旧版色彩空间的有限范围编码：2 表示 16–235（studio range）。
const LEGACY_NOMINAL_RANGE_16_235: u32 = 2 << 4;

/// 旧版色彩空间里 RGB 全范围编码：0 表示 0–255。
const LEGACY_RGB_RANGE_FULL: u32 = 0;

/// 旧版色彩空间里「播放用途」编码。
const LEGACY_USAGE_PLAYBACK: u32 = 0;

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

    /// 请求的输出尺寸非法（为 0 或奇数），缩放后无法创建 NV12 纹理。
    #[error("转换输出尺寸非法：{width}x{height}（NV12 要求宽高为偶数且非 0）")]
    InvalidOutputDimensions {
        /// 输出宽度，单位像素。
        width: u32,
        /// 输出高度，单位像素。
        height: u32,
    },

    /// 显示器旋转角度无法映射到 D3D11 的旋转枚举。
    #[error("不支持的显示器旋转值：{rotation}")]
    RotationUnsupported {
        /// `DXGI_MODE_ROTATION` 的原始数值。
        rotation: i32,
    },

    /// 显卡驱动不支持视频处理器旋转，但显示器确实处于旋转状态。
    #[error("显卡不支持视频处理器旋转（需要 {rotation}°）")]
    RotationNotSupported {
        /// 需要的旋转角度，单位度。
        rotation: u32,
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

    /// 创建 GPU 同步查询失败。
    #[error("创建 GPU 事件查询失败：{0}")]
    QueryCreation(#[source] WinError),

    /// 源纹理尺寸与转换器初始化时的尺寸不一致（例如切换了分辨率）。
    #[error(
        "源纹理尺寸 {source_width}x{source_height} 与转换器输入 {width}x{height} 不一致，需要重建转换器"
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

    /// 等待 GPU 完成超时，通常是驱动挂起或显存异常。
    #[error("等待输出槽位 {slot} 的 GPU 完成超时（>{timeout_ms}ms）")]
    GpuStalled {
        /// 槽位下标。
        slot: usize,
        /// 等待上限，单位毫秒。
        timeout_ms: u64,
    },
}

impl Nv12ConverterError {
    /// 是否由 GPU 设备丢失/驱动重置引起（底层 D3D11 调用 HRESULT 判定）。
    pub(crate) fn is_device_lost(&self) -> bool {
        match self {
            Self::VideoInterface(error)
            | Self::EnumeratorCreation(error)
            | Self::ProcessorCreation(error)
            | Self::OutputTexture(error)
            | Self::OutputView(error)
            | Self::InputView(error)
            | Self::QueryCreation(error)
            | Self::Blt(error) => super::dxgi_capture::is_device_lost_error(error),
            _ => false,
        }
    }
}

/// 单个 NV12 输出槽位（一张独立 2D NV12 纹理）。
struct OutputSlot {
    /// 该槽位自己的 NV12 2D 纹理（ArraySize=1，子资源下标恒为 0）。
    texture: ID3D11Texture2D,
    /// 子资源下标；独立 2D 纹理固定为 0，保留字段让上层接口统一。
    slice_index: u32,
    /// 纹理对应的视频处理器输出视图。
    view: ID3D11VideoProcessorOutputView,
    /// 标记「上一次写入这张纹理的 GPU 工作是否完成」的事件查询。
    fence: ID3D11Query,
    /// 是否已经提交过 GPU 工作、还没等到完成。
    fence_pending: bool,
}

/// BGRA → NV12 的 GPU 转换器。
///
/// 内部按需维护 NV12 2D 纹理池（初始 2 张、上限 12 张），每个槽位独立同步；
/// 编码器拿到槽位下标后直接提交对应纹理，下一帧再回来要新的槽位。
pub struct Nv12Converter {
    /// D3D11 设备，用于按需扩容时创建纹理和事件查询。
    device: ID3D11Device,
    /// 视频设备接口，负责创建输入/输出视图。
    video_device: ID3D11VideoDevice,
    /// 视频上下文接口，负责提交转换命令。
    video_context: ID3D11VideoContext,
    /// 新版视频上下文（Win10+），有它就用 DXGI 色彩空间枚举。
    video_context1: Option<ID3D11VideoContext1>,
    /// D3D11 设备上下文，用于提交事件查询和 Flush。
    context: ID3D11DeviceContext,
    /// 视频处理器枚举器，创建视图时需要一并传入。
    enumerator: ID3D11VideoProcessorEnumerator,
    /// 实际的色彩转换处理器。
    processor: ID3D11VideoProcessor,
    /// NV12 输出槽位；按需扩容，长度不超过 `MAX_OUTPUT_SLOT_COUNT`。
    slots: Vec<OutputSlot>,
    /// 下一次转换使用的槽位下标；扩容后指向新追加的槽位。
    next_slot: usize,
    /// 输入（桌面纹理）宽度，单位像素。
    input_width: u32,
    /// 输入（桌面纹理）高度，单位像素。
    input_height: u32,
    /// 输出（编码器输入）宽度，单位像素；旋转 90°/270° 时与输入互换。
    output_width: u32,
    /// 输出（编码器输入）高度，单位像素；旋转 90°/270° 时与输入互换。
    output_height: u32,
    /// 显示器旋转方向。
    rotation: DXGI_MODE_ROTATION,
    /// 最近一次写入的槽位下标；还没有转换过时为 `None`。
    last_slot: Option<usize>,
}

impl Nv12Converter {
    /// 用采集器的设备创建转换器（输出尺寸 = 旋转后的原始尺寸）。
    ///
    /// `width` / `height` 是桌面纹理的尺寸；`rotation` 取自
    /// `DXGI_OUTDUPL_DESC.Rotation`（见 [`crate::screen::DxgiCapture::rotation`]）。
    /// 显示器分辨率或旋转方向变化后必须重建。
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        rotation: DXGI_MODE_ROTATION,
    ) -> Result<Self, Nv12ConverterError> {
        // 原生档位：先按旋转方向互换宽高，再交给带缩放的通用构造函数。
        let (_, swaps_dimensions) = rotation_plan(rotation)?;
        let (output_width, output_height) =
            if swaps_dimensions { (height, width) } else { (width, height) };
        Self::new_scaled(device, context, width, height, rotation, output_width, output_height)
    }

    /// 创建带缩放的转换器：输入是桌面纹理尺寸，输出是编码器输入尺寸。
    ///
    /// `output_width` / `output_height` 必须是**旋转后**方向的尺寸（调用方
    /// 先判断 90°/270° 是否需要互换宽高），由视频处理器的缩放能力完成
    /// 重采样，不额外占用显存或 CPU。自适应分辨率降低档位时调用。
    pub fn new_scaled(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        rotation: DXGI_MODE_ROTATION,
        output_width: u32,
        output_height: u32,
    ) -> Result<Self, Nv12ConverterError> {
        if width == 0
            || height == 0
            || !width.is_multiple_of(NV12_ALIGNMENT)
            || !height.is_multiple_of(NV12_ALIGNMENT)
        {
            return Err(Nv12ConverterError::InvalidDimensions { width, height });
        }
        // 输出尺寸同样受 NV12 约束：0 或奇数会让输出纹理创建失败。
        if output_width == 0
            || output_height == 0
            || !output_width.is_multiple_of(NV12_ALIGNMENT)
            || !output_height.is_multiple_of(NV12_ALIGNMENT)
        {
            return Err(Nv12ConverterError::InvalidOutputDimensions {
                width: output_width,
                height: output_height,
            });
        }

        let (processor_rotation, swaps_dimensions) = rotation_plan(rotation)?;

        // SAFETY: 设备与上下文由调用方保证有效；接口转换只做 QueryInterface。
        unsafe {
            let video_device: ID3D11VideoDevice =
                device.cast().map_err(Nv12ConverterError::VideoInterface)?;
            let video_context: ID3D11VideoContext =
                context.cast().map_err(Nv12ConverterError::VideoInterface)?;
            // ID3D11VideoContext1 是 Win10 才有的接口；没有它时退回旧版色彩空间结构。
            let video_context1: Option<ID3D11VideoContext1> = context.cast().ok();

            // 输入输出帧率相同、逐行扫描；输出尺寸按旋转后的方向填写。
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
                OutputWidth: output_width,
                OutputHeight: output_height,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = video_device
                .CreateVideoProcessorEnumerator(&content)
                .map_err(Nv12ConverterError::EnumeratorCreation)?;

            let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
            enumerator
                .GetVideoProcessorCaps(&mut caps)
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

            if swaps_dimensions
                && caps.FeatureCaps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION.0 as u32 == 0
            {
                return Err(Nv12ConverterError::RotationNotSupported {
                    rotation: rotation_degrees(rotation),
                });
            }

            // 色彩空间转换要靠驱动的矩阵/范围转换能力，缺失时只告警不失败：
            // 驱动通常仍会做正确转换，只是没有在 caps 里声明。
            if caps.DeviceCaps & D3D11_VIDEO_PROCESSOR_DEVICE_CAPS_YCbCr_MATRIX_CONVERSION.0 as u32
                == 0
            {
                tracing::warn!("视频处理器未声明 BT.601/BT.709 矩阵转换能力，颜色可能有偏差");
            }
            if caps.DeviceCaps & D3D11_VIDEO_PROCESSOR_DEVICE_CAPS_RGB_RANGE_CONVERSION.0 as u32
                == 0
            {
                tracing::warn!("视频处理器未声明 RGB 范围转换能力，暗部/高光可能被裁切");
            }

            let processor = video_device
                .CreateVideoProcessor(&enumerator, DEFAULT_RATE_CONVERSION_INDEX)
                .map_err(Nv12ConverterError::ProcessorCreation)?;

            // 桌面帧是整帧逐行扫描，明确告诉处理器，避免驱动按默认隔行处理。
            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                STREAM_INDEX,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );

            if swaps_dimensions {
                video_context.VideoProcessorSetStreamRotation(
                    &processor,
                    STREAM_INDEX,
                    true,
                    processor_rotation,
                );
            }

            // 输入：sRGB 全范围；输出：BT.709 有限范围。
            // 新版接口用 DXGI 色彩空间枚举，语义比旧版位域清晰。
            if let Some(context1) = &video_context1 {
                context1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    STREAM_INDEX,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                context1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            } else {
                let input_space =
                    D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: legacy_input_color_space() };
                let output_space =
                    D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: legacy_output_color_space() };
                video_context.VideoProcessorSetStreamColorSpace(
                    &processor,
                    STREAM_INDEX,
                    &input_space,
                );
                video_context.VideoProcessorSetOutputColorSpace(&processor, &output_space);
            }

            const H_ENV: u64 = crate::strhash::fnv1a64(b"SPECTER_NV12_SLOTS");
            let initial_slots = crate::strhash::env_var_hashed(H_ENV)
                .and_then(|v| v.into_string().ok())
                .and_then(|raw| raw.trim().parse::<usize>().ok())
                .filter(|count| (1..=MAX_OUTPUT_SLOT_COUNT).contains(count))
                .unwrap_or(INITIAL_OUTPUT_SLOT_COUNT);
            if initial_slots != INITIAL_OUTPUT_SLOT_COUNT {
                tracing::warn!(slots = initial_slots, "诊断开关生效：覆盖 NV12 初始输出槽位数量");
            }
            let mut slots = Vec::with_capacity(initial_slots);
            for slot_index in 0..initial_slots {
                slots.push(create_output_slot(
                    device,
                    &video_device,
                    &enumerator,
                    output_width,
                    output_height,
                    slot_index,
                )?);
            }

            tracing::info!(
                input_width = width,
                input_height = height,
                output_width,
                output_height,
                rotation = rotation.0,
                slots = initial_slots,
                max_slots = MAX_OUTPUT_SLOT_COUNT,
                color_space = "BT.709 limited",
                "NV12 转换器已就绪（GPU 内 BGRA→NV12，按需扩池与 GPU 同步）"
            );

            Ok(Self {
                device: device.clone(),
                video_device,
                video_context,
                video_context1,
                context: context.clone(),
                enumerator,
                processor,
                slots,
                next_slot: 0,
                input_width: width,
                input_height: height,
                output_width,
                output_height,
                rotation,
                last_slot: None,
            })
        }
    }

    /// 把一帧 BGRA 桌面纹理转换成 NV12，返回本次写入的槽位下标。
    ///
    /// 返回时命令已提交到 GPU；调用方应尽快把 [`Self::texture`] 包成样本送给
    /// 编码器。槽位会按当前池大小轮转，复用前会等待上一次 Blt 真正完成，并由
    /// 上层保证编码器已不再引用该纹理。
    pub fn convert(&mut self, source: &ID3D11Texture2D) -> Result<usize, Nv12ConverterError> {
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: source 是调用方传入的有效纹理，指针指向栈上结构体。
        unsafe { source.GetDesc(&mut source_desc) };
        if source_desc.Width != self.input_width || source_desc.Height != self.input_height {
            return Err(Nv12ConverterError::DimensionMismatch {
                source_width: source_desc.Width,
                source_height: source_desc.Height,
                width: self.input_width,
                height: self.input_height,
            });
        }

        let slot_index = self.next_slot_index();
        self.wait_slot_idle(slot_index)?;
        self.next_slot = (slot_index + 1) % self.slots.len();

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
            self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.slots[slot_index].view,
                0,
                &streams,
            )
        };
        // SAFETY: Blt 已返回，不会再访问 pInputSurface。
        unsafe { ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        blt_result.map_err(Nv12ConverterError::Blt)?;

        // 在同一个设备上下文上打一个事件查询，标记这张纹理的写入工作到此为止。
        // Flush 把命令推给驱动，编码器在自己的线程里读纹理时不会看到空队列。
        // SAFETY: 查询对象与上下文均有效。
        unsafe {
            self.context.End(&self.slots[slot_index].fence);
            self.context.Flush();
        }
        self.slots[slot_index].fence_pending = true;
        self.last_slot = Some(slot_index);
        Ok(slot_index)
    }

    /// 最近一次转换得到的 NV12 纹理。
    ///
    /// 还没有成功转换过时返回 `None`；编码器应优先使用 `convert` 返回的槽位，
    /// 这个接口主要给探针和调试代码用。
    pub fn output_texture(&self) -> Option<&ID3D11Texture2D> {
        self.last_slot.map(|slot| &self.slots[slot].texture)
    }

    /// 指定槽位的 NV12 纹理（独立 2D 纹理，ArraySize=1）。
    pub fn texture(&self, slot_index: usize) -> Option<&ID3D11Texture2D> {
        self.slots.get(slot_index).map(|slot| &slot.texture)
    }

    /// 指定槽位的 D3D11 子资源下标；独立 2D 纹理固定为 0。
    pub fn slice_index(&self, slot_index: usize) -> Option<u32> {
        self.slots.get(slot_index).map(|slot| slot.slice_index)
    }

    /// 输入宽度（桌面纹理），单位像素。
    pub fn input_width(&self) -> u32 {
        self.input_width
    }

    /// 输入高度（桌面纹理），单位像素。
    pub fn input_height(&self) -> u32 {
        self.input_height
    }

    /// 输出宽度（编码器输入），单位像素。
    pub fn width(&self) -> u32 {
        self.output_width
    }

    /// 输出高度（编码器输入），单位像素。
    pub fn height(&self) -> u32 {
        self.output_height
    }

    /// 当前显示器旋转方向。
    pub fn rotation(&self) -> DXGI_MODE_ROTATION {
        self.rotation
    }

    /// 是否使用 Win10+ 的 DXGI 色彩空间接口。
    pub fn uses_modern_color_space(&self) -> bool {
        self.video_context1.is_some()
    }

    /// 计算下一个要写入的槽位，按当前池大小循环。
    pub(crate) fn next_slot_index(&self) -> usize {
        if self.slots.is_empty() { 0 } else { self.next_slot % self.slots.len() }
    }

    /// 当前已分配的 NV12 输出槽位数量。
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// 按需扩容一张输出纹理并让它成为下一次转换的目标。
    ///
    /// 达到 [`MAX_OUTPUT_SLOT_COUNT`] 后返回 `Ok(None)`，由上层按槽位背压处理。
    pub fn grow_slot(&mut self) -> Result<Option<usize>, Nv12ConverterError> {
        if self.slots.len() >= MAX_OUTPUT_SLOT_COUNT {
            return Ok(None);
        }
        let slot_index = self.slots.len();
        let slot = create_output_slot(
            &self.device,
            &self.video_device,
            &self.enumerator,
            self.output_width,
            self.output_height,
            slot_index,
        )?;
        self.slots.push(slot);
        self.next_slot = slot_index;
        tracing::info!(
            slot_index,
            slots = self.slots.len(),
            max_slots = MAX_OUTPUT_SLOT_COUNT,
            width = self.output_width,
            height = self.output_height,
            "NV12 输出纹理池按需扩容"
        );
        Ok(Some(slot_index))
    }

    /// 空闲时回收尾部多余槽位，至少保留 `target` 张纹理。
    ///
    /// 调用方必须保证被回收槽位已不再被编码器引用，且 `last_slot` 不在回收
    /// 范围内（否则静帧复送会失去当前画面）。返回实际回收的张数。
    pub fn shrink_to(&mut self, target: usize) -> Result<usize, Nv12ConverterError> {
        let target = target.max(1).min(self.slots.len());
        let mut removed = 0usize;
        while self.slots.len() > target {
            let slot_index = self.slots.len() - 1;
            if self.last_slot == Some(slot_index) {
                break;
            }
            self.wait_slot_idle(slot_index)?;
            self.slots.pop();
            removed += 1;
        }
        if self.next_slot >= self.slots.len() {
            self.next_slot = 0;
        }
        if self.last_slot.is_some_and(|slot| slot >= self.slots.len()) {
            // 防御性兜底：正常调用方不会回收 last_slot，真遇到时清掉避免越界。
            self.last_slot = None;
        }
        if removed > 0 {
            tracing::info!(
                removed,
                slots = self.slots.len(),
                max_slots = MAX_OUTPUT_SLOT_COUNT,
                "NV12 输出纹理池空闲缩容"
            );
        }
        Ok(removed)
    }

    /// 复用槽位前等待它上一次的 GPU 写入完成。
    fn wait_slot_idle(&mut self, slot_index: usize) -> Result<(), Nv12ConverterError> {
        if !self.slots[slot_index].fence_pending {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_millis(FENCE_TIMEOUT_MS);
        loop {
            // SAFETY: 查询对象与上下文有效；`GetData` 在查询未完成时返回失败（S_FALSE）。
            let ready =
                unsafe { self.context.GetData(&self.slots[slot_index].fence, None, 0, 0).is_ok() };
            if ready {
                self.slots[slot_index].fence_pending = false;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Nv12ConverterError::GpuStalled {
                    slot: slot_index,
                    timeout_ms: FENCE_TIMEOUT_MS,
                });
            }
            std::thread::yield_now();
        }
    }
}

/// 把 DXGI 的旋转方向映射成 D3D11 视频处理器的旋转枚举。
///
/// 返回 `(处理器枚举, 是否交换宽高)`。`UNSPECIFIED` 按不旋转处理。
fn rotation_plan(
    rotation: DXGI_MODE_ROTATION,
) -> Result<(D3D11_VIDEO_PROCESSOR_ROTATION, bool), Nv12ConverterError> {
    if rotation == DXGI_MODE_ROTATION_IDENTITY || rotation == DXGI_MODE_ROTATION_UNSPECIFIED {
        return Ok((D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, false));
    }
    if rotation == DXGI_MODE_ROTATION_ROTATE90 {
        return Ok((D3D11_VIDEO_PROCESSOR_ROTATION_90, true));
    }
    if rotation == DXGI_MODE_ROTATION_ROTATE180 {
        return Ok((D3D11_VIDEO_PROCESSOR_ROTATION_180, false));
    }
    if rotation == DXGI_MODE_ROTATION_ROTATE270 {
        return Ok((D3D11_VIDEO_PROCESSOR_ROTATION_270, true));
    }
    Err(Nv12ConverterError::RotationUnsupported { rotation: rotation.0 })
}

/// 旋转方向的度数，仅用于日志与错误信息。
fn rotation_degrees(rotation: DXGI_MODE_ROTATION) -> u32 {
    if rotation == DXGI_MODE_ROTATION_ROTATE90 {
        90
    } else if rotation == DXGI_MODE_ROTATION_ROTATE180 {
        180
    } else if rotation == DXGI_MODE_ROTATION_ROTATE270 {
        270
    } else {
        0
    }
}

/// 旧版色彩空间位域：输入是 sRGB 全范围（0–255）。
fn legacy_input_color_space() -> u32 {
    LEGACY_USAGE_PLAYBACK | LEGACY_RGB_RANGE_FULL
}

/// 旧版色彩空间位域：输出是 BT.709 有限范围（16–235）。
fn legacy_output_color_space() -> u32 {
    LEGACY_USAGE_PLAYBACK | LEGACY_COLOR_MATRIX_BT709 | LEGACY_NOMINAL_RANGE_16_235
}

/// 创建一张 NV12 输出纹理，并创建对应的视频处理器输出视图和事件查询。
///
/// 对齐旧 C++ FFmpeg hwframe 池的纹理描述：NV12、DEFAULT 用途、
/// `RENDER_TARGET | SHADER_RESOURCE` 绑定的独立 2D 纹理（ArraySize=1）。
/// 旧 C++ 的 `AVD3D11VAFramesContext` 虽然设了 12 帧池，但因为带有
/// `RENDER_TARGET`，FFmpeg 实际走的是逐张分配 `ArraySize=1` 的路径。
fn create_output_slot(
    device: &ID3D11Device,
    video_device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    width: u32,
    height: u32,
    slot_index: usize,
) -> Result<OutputSlot, Nv12ConverterError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: device 有效，描述指向栈上数据。
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(Nv12ConverterError::OutputTexture)?;
    }
    let texture = texture.ok_or(Nv12ConverterError::Incomplete("ID3D11Texture2D"))?;

    let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
        },
    };
    let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
    // SAFETY: 纹理与枚举器有效，描述指向栈上数据。
    unsafe {
        video_device
            .CreateVideoProcessorOutputView(
                &texture,
                enumerator,
                &output_desc,
                Some(&mut output_view),
            )
            .map_err(Nv12ConverterError::OutputView)?;
    }
    let view =
        output_view.ok_or(Nv12ConverterError::Incomplete("ID3D11VideoProcessorOutputView"))?;

    let query_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
    let mut fence: Option<ID3D11Query> = None;
    // SAFETY: device 有效，描述指向栈上数据。
    unsafe {
        device
            .CreateQuery(&query_desc, Some(&mut fence))
            .map_err(Nv12ConverterError::QueryCreation)?;
    }
    let fence = fence.ok_or(Nv12ConverterError::Incomplete("ID3D11Query"))?;

    tracing::debug!(slot_index, width, height, "NV12 输出槽位已创建");

    Ok(OutputSlot { texture, slice_index: 0, view, fence, fence_pending: false })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 0° 与 180° 不交换宽高；90°/270° 交换。
    #[test]
    fn rotation_plan_swaps_dimensions_for_quarter_turns() {
        assert_eq!(
            rotation_plan(DXGI_MODE_ROTATION_IDENTITY).expect("0°"),
            (D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, false)
        );
        assert_eq!(
            rotation_plan(DXGI_MODE_ROTATION_ROTATE90).expect("90°"),
            (D3D11_VIDEO_PROCESSOR_ROTATION_90, true)
        );
        assert_eq!(
            rotation_plan(DXGI_MODE_ROTATION_ROTATE180).expect("180°"),
            (D3D11_VIDEO_PROCESSOR_ROTATION_180, false)
        );
        assert_eq!(
            rotation_plan(DXGI_MODE_ROTATION_ROTATE270).expect("270°"),
            (D3D11_VIDEO_PROCESSOR_ROTATION_270, true)
        );
    }

    /// `UNSPECIFIED` 按 0° 处理，不能把画面拒之门外。
    #[test]
    fn rotation_plan_treats_unspecified_as_identity() {
        let plan = rotation_plan(DXGI_MODE_ROTATION_UNSPECIFIED);
        assert_eq!(plan.expect("UNSPECIFIED"), (D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, false));
    }

    /// 未知数值必须报错，避免静默输出方向错误的画面。
    #[test]
    fn rotation_plan_rejects_unknown_values() {
        let error = rotation_plan(DXGI_MODE_ROTATION(99)).expect_err("99 应当报错");
        assert!(matches!(error, Nv12ConverterError::RotationUnsupported { rotation: 99 }));
    }

    /// 旧版色彩空间位域：输入全范围，输出 BT.709 有限范围。
    #[test]
    fn legacy_color_space_bits_are_explicit() {
        assert_eq!(legacy_input_color_space(), 0);
        assert_eq!(legacy_output_color_space(), 0x24);
    }

    /// 旋转角度只用于日志/报错文本。
    #[test]
    fn rotation_degrees_matches_enum() {
        assert_eq!(rotation_degrees(DXGI_MODE_ROTATION_IDENTITY), 0);
        assert_eq!(rotation_degrees(DXGI_MODE_ROTATION_ROTATE90), 90);
        assert_eq!(rotation_degrees(DXGI_MODE_ROTATION_ROTATE180), 180);
        assert_eq!(rotation_degrees(DXGI_MODE_ROTATION_ROTATE270), 270);
    }
}
