//! Media Foundation 软件 H.264 编码器（S7 兜底）。
//!
//! 用途：机器没有硬件 H.264 编码器，或硬件编码器类型协商失败时，
//! 退回 Windows 自带的同步软件编码器，让屏幕流继续可用。
//!
//! 与硬件路径（S6）的关键差别：
//! - 软件 MFT **不能**读 D3D11 纹理，输入必须是 CPU 内存里的连续 NV12；
//!   因此每帧多一次「GPU 纹理 → STAGING 纹理 → CPU 内存」的回读，
//!   这也是软件兜底必然存在的成本。
//! - 同步 MFT 没有 `IMFMediaEventGenerator`：不能等事件，也不能
//!   `cast::<IMFMediaEventGenerator>()`；送完帧后直接循环 `ProcessOutput`，
//!   直到返回 `MF_E_TRANSFORM_NEED_MORE_INPUT`。
//! - 软件编码器通常不自带输出样本，调用方要按 `GetOutputStreamInfo`
//!   给出的 `cbSize` 自行分配样本和缓冲区。
//!
//! 上层建议使用 `ScreenEncoder`：它在构造时自动「先硬件、后软件」，
//! 调用方不需要关心当前走的是哪条路径。只有探针或排障时才直接使用本类型。
//!
//! 回读注意：映射 NV12 纹理后，亮度与色度平面都按 `RowPitch` 逐行拷贝，
//! 不能把整块内存一次拷走——行尾可能有驱动补齐的填充字节。
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQualityVsSpeed,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncCommonRealTime,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncNumWorkerThreads, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
    ICodecAPI, IMFActivate, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFNominalRange_16_235, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_ENUM_FLAG_TRANSCODE_ONLY,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709,
};
use windows::Win32::System::Variant::{VariantToBoolean, VariantToUInt32};
use windows::core::Interface;

use super::mf_encoder::{
    DEFAULT_GOP_SIZE, EncodedPacket, H264_PROFILE_HIGH, H264_PROFILE_MAIN, MfEncoderConfig,
    MfEncoderError, MfSession, PacketOutcome, activate_name, enumerate_encoders, pack_pair,
    packet_from_sample, read_sequence_header, remember_parameter_sets, set_codec_u32, variant_bool,
    variant_u32,
};

/// NV12 平均每像素 1.5 字节：Y 平面全采样，UV 平面各半采样。
/// 分子分母分开写，避免浮点运算和取整误差。
const NV12_SIZE_NUMERATOR: u64 = 3;
const NV12_SIZE_DENOMINATOR: u64 = 2;

/// 软件编码器没有上报输出缓冲区大小时使用的兜底值（4 MiB）。
///
/// 参考值：1080p 的软件 H.264 输出缓冲区约 3.7 MiB；
/// 4 MiB 足以覆盖 1080p，4K 场景仍应由编码器上报真实大小。
const DEFAULT_OUTPUT_BUFFER_BYTES: u32 = 4 * 1024 * 1024;

/// 单次 `poll` 最多取走的输出段数。
/// 同步编码器正常每帧只出一段；设上限是为了驱动异常时不死循环。
const MAX_OUTPUTS_PER_POLL: usize = 8;

/// `eAVEncCommonRateControlMode_CBR`：固定码率模式。
///
/// 取值来自 Windows SDK `codecapi.h` 的 `eAVEncCommonRateControlMode` 枚举：
/// CBR = 0、PeakConstrainedVBR = 1、UnconstrainedVBR = 2、Quality = 3。
/// 系统软件编码器默认走不受约束的 VBR；CBR 本身不会改变已建好的帧池大小，
/// 它的作用是与下面的缓冲参数一起，在类型协商之前把码控参数固定下来。
const RATE_CONTROL_CBR: u32 = 0;

/// CBR 码控缓冲区的时长，单位毫秒。
///
/// 1 秒足以平滑帧间码率波动，是码控缓冲的时长口径；真正缩小帧池靠的是设置时机。
const RATE_CONTROL_BUFFER_MS: u32 = 1000;

/// `CODECAPI_AVEncVideoForceKeyFrame` 打开关键帧的取值。
///
/// 该属性是「对下一帧生效」的开关；1 表示强制 IDR，0 表示解除。
/// Windows 自带编码器要求 VT_UI4，因此用 u32 常量而不是 bool。
const FORCE_KEYFRAME_ON: u32 = 1;

const MILLIS_PER_SECOND: u32 = 1000;

/// `CODECAPI_AVEncCommonQualityVsSpeed` 的取值：100 = 最偏向速度、画质最低。
///
/// 兜底路径跑在弱 CPU 上（例如 Celeron J4125），默认画质档位只有约 4 fps；
/// 这里保持分辨率、帧率、码率不变，只把编码复杂度调到最快档。
const QUALITY_VS_SPEED_FASTEST: u32 = 100;

/// 软件编码器工作线程数的下限。
///
/// 单线程编码 1080×2284 实测单帧约 36 ms，追不上 30 fps；至少给 2 个线程，
/// 避免弱核机器直接掉到 20 fps 档。
const SOFTWARE_ENCODER_WORKER_THREADS_MIN: u32 = 2;

/// 软件编码器工作线程数的上限。
///
/// 本机 12 逻辑核实测（1080×2284、8 Mbps CBR、QualityVsSpeed=100）：
/// 2 线程 35.9 ms/帧、4 线程 24.5 ms、6 线程 17.0 ms、8 线程 15.0 ms、
/// 10 线程 13.7 ms。10 线程以上收益已小于计时抖动，再增加只会和采集、
/// 发送线程抢核，因此封顶 10。
const SOFTWARE_ENCODER_WORKER_THREADS_MAX: u32 = 10;

/// 按本机逻辑核数决定软件编码线程数。
///
/// 4 核机器给 4 个（实测比 2 个快 32%），12 逻辑核机器给 10 个；
/// 取 `available_parallelism` 而不是硬编码，是为了同一份二进制在
/// 弱核与多核机器上都能跑满 30 fps。
fn software_encoder_worker_threads() -> u32 {
    let logical = std::thread::available_parallelism()
        .map(|count| count.get() as u32)
        .unwrap_or(SOFTWARE_ENCODER_WORKER_THREADS_MIN);
    logical.clamp(SOFTWARE_ENCODER_WORKER_THREADS_MIN, SOFTWARE_ENCODER_WORKER_THREADS_MAX)
}

/// 单个软件候选编码器配置成功后的产物。
struct ConfiguredSoftwareEncoder {
    /// 已激活并完成类型协商的同步 MFT。
    mft: IMFTransform,
    /// 高级编码参数接口；Windows 自带编码器通常都有，缺失也能工作。
    codec_api: Option<ICodecAPI>,
    /// 编码器是否自己分配输出样本（Windows 自带编码器一般声明可以，但这里仍按标志判断）。
    output_provides_samples: bool,
    /// 编码器要求的输出缓冲区大小，单位字节。
    output_buffer_size: u32,
    /// 输出媒体类型里携带的 SPS/PPS，用于补齐关键帧。
    sequence_header: Vec<u8>,
    /// 编码器友好名称，日志与排障用。
    encoder_name: String,
    /// 实际落地的 Profile（Main 或 High）。
    profile: u32,
}

/// NV12 纹理回读器：GPU 纹理 → STAGING 纹理 → CPU 内存。
///
/// 软件编码和「硬件编码 + CPU 输入」兜底共用同一份回读实现。
/// 本机 AMD 实测：AMDh264Encoder 直接读 D3D11 纹理时输出样本全为 0xFF，
/// 改为 CPU 内存样本后恢复正常，因此硬件路径也需要这条回读链路。
pub(crate) struct Nv12Readback {
    /// 设备上下文，用于 CopyResource / Map / Unmap。
    context: ID3D11DeviceContext,
    /// CPU 可读的 NV12 暂存纹理；尺寸固定，构造时创建一次。
    staging: ID3D11Texture2D,
    /// 帧宽度，单位像素。
    width: u32,
    /// 帧高度，单位像素。
    height: u32,
    /// 一帧 NV12 的字节数。
    buffer_size: u32,
}

impl Nv12Readback {
    /// 按设备与帧尺寸创建回读器。
    pub(crate) fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<Self, MfEncoderError> {
        let buffer_size = nv12_buffer_size_for(width, height)?;
        let staging = create_staging_texture(device, width, height)?;
        Ok(Self { context: context.clone(), staging, width, height, buffer_size })
    }

    /// 一帧 NV12 的字节数。
    pub(crate) fn buffer_size(&self) -> u32 {
        self.buffer_size
    }

    /// 把 NV12 纹理的指定数组层回读到新建的内存缓冲区。
    pub(crate) fn copy_to_buffer(
        &self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
    ) -> Result<IMFMediaBuffer, MfEncoderError> {
        // SAFETY: 缓冲区大小由构造时校验过的帧尺寸决定。
        let buffer = unsafe { MFCreateMemoryBuffer(self.buffer_size)? };
        self.copy_into(texture, subresource_index, &buffer)?;
        Ok(buffer)
    }

    /// 把 NV12 纹理的指定子资源异步拷到 STAGING 纹理。
    ///
    /// 当前槽位都是独立 2D 纹理（ArraySize=1，子资源下标恒为 0），走
    /// `CopyResource` 整张拷贝；调用后立即 `Flush`，让 GPU 在下一拍
    /// [`Self::finish_copy_into`] 读取前先把拷贝做完，从而与编码器消费上一帧重叠。
    pub(crate) fn begin_copy(
        &self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
    ) -> Result<(), MfEncoderError> {
        // SAFETY: staging 是单层 2D NV12 纹理（子资源 0），与 texture 尺寸/格式一致。
        unsafe {
            if subresource_index == 0 {
                self.context.CopyResource(&self.staging, texture);
            } else {
                self.context.CopySubresourceRegion(
                    &self.staging,
                    0,
                    0,
                    0,
                    0,
                    texture,
                    subresource_index,
                    None,
                );
            }
        }
        // SAFETY: context 有效；Flush 只是把已提交的 GPU 命令推给驱动。
        unsafe { self.context.Flush() };
        Ok(())
    }

    /// 把 STAGING 纹理里已拷好的 NV12 帧复制到 CPU 内存缓冲区。
    pub(crate) fn finish_copy_into(&self, buffer: &IMFMediaBuffer) -> Result<(), MfEncoderError> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: staging 是 STAGING 用途、CPU 可读纹理；mapped 是栈上输出结构。
        if let Err(error) =
            unsafe { self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        {
            return Err(MfEncoderError::SubmitInput(error));
        }
        if mapped.pData.is_null() {
            // SAFETY: Map 成功就必须 Unmap。
            unsafe { self.context.Unmap(&self.staging, 0) };
            return Err(MfEncoderError::ReadbackNull { stage: "Map" });
        }

        let mut destination: *mut u8 = std::ptr::null_mut();
        let mut max_len = 0u32;
        // 先完成 GPU 同步并拿到映射指针，再锁目标内存缓冲，缩短持锁时间。
        // SAFETY: destination/max_len 是本栈变量，buffer 在 Unlock 前保持有效。
        if let Err(error) = unsafe { buffer.Lock(&mut destination, Some(&mut max_len), None) } {
            // SAFETY: 与上面的 Map 配对。
            unsafe { self.context.Unmap(&self.staging, 0) };
            return Err(MfEncoderError::SubmitInput(error));
        }
        if destination.is_null() || max_len < self.buffer_size {
            // SAFETY: Map 与 Lock 都已成功，必须配对释放。
            unsafe {
                self.context.Unmap(&self.staging, 0);
                let _ = buffer.Unlock();
            }
            return Err(MfEncoderError::InputBufferTooSmall {
                needed: self.buffer_size,
                actual: max_len,
            });
        }

        let width = self.width as usize;
        let height = self.height as usize;
        let row_pitch = mapped.RowPitch as usize;
        let source = mapped.pData as *const u8;

        // SAFETY: 拷贝范围由纹理尺寸与 RowPitch 决定，均来自驱动返回的真实布局；
        // 目标缓冲区已确认至少 buffer_size 字节。
        unsafe {
            if row_pitch == width {
                // RowPitch 与有效宽度一致时 NV12 两平面在内存中完全连续，一次拷贝完成。
                std::ptr::copy_nonoverlapping(source, destination, self.buffer_size as usize);
            } else {
                // 亮度平面：height 行，每行有效宽度 width 字节。
                for row in 0..height {
                    std::ptr::copy_nonoverlapping(
                        source.add(row * row_pitch),
                        destination.add(row * width),
                        width,
                    );
                }
                // 色度平面：紧跟在亮度平面之后，偏移 RowPitch * height，
                // 行数减半、每行仍是 width 字节（UV 交错）。
                let chroma_source = source.add(row_pitch * height);
                let chroma_destination = destination.add(width * height);
                for row in 0..height / 2 {
                    std::ptr::copy_nonoverlapping(
                        chroma_source.add(row * row_pitch),
                        chroma_destination.add(row * width),
                        width,
                    );
                }
            }
        }

        // SAFETY: 同一缓冲区的 Unmap / Unlock 必须与上面的 Map / Lock 配对。
        let length_result = unsafe { buffer.SetCurrentLength(self.buffer_size) };
        unsafe { self.context.Unmap(&self.staging, 0) };
        let unlock_result = unsafe { buffer.Unlock() };
        length_result?;
        unlock_result?;
        Ok(())
    }

    /// 同步完成一次回读：发起 GPU 拷贝后立刻等待并复制到 CPU 缓冲区。
    ///
    /// 同步软件编码器使用；硬件 CPU 输入兜底走 [`Self::begin_copy`] +
    /// [`Self::finish_copy_into`] 的跨拍流水线，避免 Map 卡在 GPU 拷贝上。
    pub(crate) fn copy_into(
        &self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
        buffer: &IMFMediaBuffer,
    ) -> Result<(), MfEncoderError> {
        self.begin_copy(texture, subresource_index)?;
        self.finish_copy_into(buffer)
    }
}

/// 软件 H.264 编码器（同步 MFT，NV12 走 CPU 内存）。
///
/// 使用顺序与硬件版保持一致，方便上层统一调用：
/// 1. `try_submit()` 送一帧（编码器暂时不收时返回 `Ok(false)`，调用方保留该帧重试）；
/// 2. 每轮调用 `poll()` 取走已编码码流；
/// 3. 丢帧或新客户端接入时调用 `request_keyframe()`。
///
/// `needs_input()` 恒为 `true`：同步 MFT 没有「要输入」事件，能否接收
/// 由 `ProcessInput` 的返回值决定（`MF_E_NOTACCEPTING` 表示先取输出）。
pub struct MfSoftwareH264Encoder {
    /// 同步编码器变换对象。
    mft: IMFTransform,
    /// 高级编码参数接口。
    codec_api: Option<ICodecAPI>,
    /// GPU→CPU 回读器（STAGING 纹理 + Map 逐行拷贝）。
    readback: Nv12Readback,
    /// 启动参数。
    config: MfEncoderConfig,
    /// 每帧时长，单位 100 纳秒。
    frame_duration_100ns: i64,
    /// 编码器是否自带输出样本。
    output_provides_samples: bool,
    /// 输出缓冲区大小，单位字节。
    output_buffer_size: u32,
    /// 复用的输入样本；构造时创建，避免每帧重新分配 3~4 MB 缓冲。
    input_sample: IMFSample,
    /// 输入样本里的 MF 缓冲区，大小固定为一帧 NV12。
    input_buffer: IMFMediaBuffer,
    /// 输入样本是否已被编码器接收、尚未完全消费。
    ///
    /// 同步 MFT 接受输入后可能继续持有样本，直到 `ProcessOutput`
    /// 返回 `MF_E_TRANSFORM_NEED_MORE_INPUT`；此期间绝不能覆写缓冲区。
    input_in_use: bool,
    /// 复用的输出样本；仅当编码器不自带样本时使用。
    output_sample: Option<IMFSample>,
    /// 输出类型携带的 SPS/PPS。
    sequence_header: Vec<u8>,
    /// 下一次送帧时是否强制关键帧。
    keyframe_requested: bool,
    /// 已成功提交的帧数。
    frames_submitted: u64,
    /// 已产出的码流段数。
    packets_emitted: u64,
    /// 编码器给出输出事件、但样本为空的次数。
    empty_outputs: u64,
    /// 有字节但缺少 Annex-B 起始码的垃圾输出次数。
    garbage_outputs: u64,
    /// 驱动友好名称。
    encoder_name: String,
    /// 实际 Profile。
    profile: u32,
    /// 累计 GPU→CPU 回读耗时（CopyResource + Map + 行拷贝 + Unmap）。
    copy_back_elapsed: Duration,
    /// 已完成回读的帧数，用于把累计耗时换算成单帧平均值。
    copy_back_frames: u64,
    /// MF 运行时守卫；必须保持在最后一个字段，保证先释放 COM 对象再 MFShutdown。
    #[allow(dead_code)]
    session: MfSession,
}

impl MfSoftwareH264Encoder {
    /// 创建软件 H.264 编码器。
    ///
    /// 枚举系统里的同步 H.264 编码器并逐个尝试；第一个配置成功的即被采用。
    /// `device` 只用于创建 STAGING 纹理，`context` 会被长期持有用于回读。
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
    ) -> Result<Self, MfEncoderError> {
        config.validate()?;
        let session = MfSession::start()?;

        // 同步编码器 + 本地 MFT + 允许转码专用 MFT：Windows 自带的
        // H.264 编码器在这一组标志下才会被枚举出来。
        let sync_flags =
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        let mut candidates = enumerate_encoders(sync_flags | MFT_ENUM_FLAG_TRANSCODE_ONLY)?;
        // 个别系统会把所有软件编码器都登记在 TRANSCODE_ONLY 之外的类型里，
        // 带这个标志反而枚举为空；去掉后再试一次，避免误判「没有软件编码器」。
        if candidates.is_empty() {
            tracing::debug!("带 TRANSCODE_ONLY 标志没有枚举到软件编码器，去掉后重试");
            candidates = enumerate_encoders(sync_flags)?;
        }
        if candidates.is_empty() {
            return Err(MfEncoderError::NoUsableSoftwareEncoder {
                last_error: "MFTEnumEx 没有枚举到软件 H.264 编码器".to_string(),
            });
        }

        // 回读器（STAGING 纹理）只与设备/尺寸有关，所有候选共用一份。
        let readback = Nv12Readback::new(device, context, config.width, config.height)?;
        let input_buffer_size = readback.buffer_size();
        // 输入样本与缓冲区只分配一次；后续每帧复用，避免 30 fps 下
        // 每秒分配/释放约 90 MB 的 NV12 输入缓冲。
        let (input_sample, input_buffer) = create_input_sample(input_buffer_size)?;

        let mut last_error = String::from("没有尝试任何软件候选编码器");
        for activate in &candidates {
            let candidate_name = activate_name(activate);
            match configure_candidate(activate, config) {
                Ok(configured) => {
                    tracing::info!(
                        encoder = %configured.encoder_name,
                        width = config.width,
                        height = config.height,
                        fps = config.fps,
                        bitrate_bps = config.bitrate_bps,
                        profile = configured.profile,
                        provides_samples = configured.output_provides_samples,
                        output_buffer_bytes = configured.output_buffer_size,
                        input_buffer_bytes = input_buffer_size,
                        "软件 H.264 编码器就绪（同步 MFT，NV12 CPU 回读）"
                    );
                    return Ok(Self {
                        mft: configured.mft,
                        codec_api: configured.codec_api,
                        readback,
                        config,
                        frame_duration_100ns: config.frame_duration_100ns(),
                        output_provides_samples: configured.output_provides_samples,
                        output_buffer_size: configured.output_buffer_size,
                        input_sample,
                        input_buffer,
                        input_in_use: false,
                        output_sample: None,
                        sequence_header: configured.sequence_header,
                        keyframe_requested: true,
                        frames_submitted: 0,
                        packets_emitted: 0,
                        empty_outputs: 0,
                        garbage_outputs: 0,
                        encoder_name: configured.encoder_name,
                        profile: configured.profile,
                        copy_back_elapsed: Duration::ZERO,
                        copy_back_frames: 0,
                        session,
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        encoder = %candidate_name,
                        %error,
                        "软件候选编码器配置失败，继续尝试下一个"
                    );
                    last_error = format!("{candidate_name}: {error}");
                }
            }
        }

        Err(MfEncoderError::NoUsableSoftwareEncoder { last_error })
    }

    /// 同步编码器始终可以尝试接收输入；真正能否接收由 `try_submit` 的返回值决定。
    pub fn needs_input(&self) -> bool {
        true
    }

    /// 请求下一个提交的帧编码成关键帧。
    pub fn request_keyframe(&mut self) {
        self.keyframe_requested = true;
    }

    /// 编码器上报的名称。
    pub fn encoder_name(&self) -> &str {
        &self.encoder_name
    }

    /// 实际使用的 H.264 Profile 数值。
    pub fn profile(&self) -> u32 {
        self.profile
    }

    /// 已提交帧数。
    pub fn frames_submitted(&self) -> u64 {
        self.frames_submitted
    }

    /// 已产出码流段数。
    pub fn packets_emitted(&self) -> u64 {
        self.packets_emitted
    }

    /// 编码器主动不输出的次数（有输出事件但样本为空）。
    pub fn empty_outputs(&self) -> u64 {
        self.empty_outputs
    }

    /// 驱动垃圾输出的次数（有字节但缺少 Annex-B 起始码）。
    pub fn garbage_outputs(&self) -> u64 {
        self.garbage_outputs
    }

    /// 输出类型携带的 SPS/PPS 字节数；为 0 表示编码器没有单独给出。
    pub fn sequence_header_len(&self) -> usize {
        self.sequence_header.len()
    }

    /// 累计回读耗时，用于评估软件兜底的 CPU 成本。
    pub fn copy_back_elapsed(&self) -> Duration {
        self.copy_back_elapsed
    }

    /// 已完成回读的帧数，与累计耗时配对换算单帧平均值。
    pub fn copy_back_frames(&self) -> u64 {
        self.copy_back_frames
    }

    /// 把一张 NV12 纹理数组的指定层送进软件编码器。
    ///
    /// 返回 `Ok(true)` 表示已接收；`Ok(false)` 表示编码器暂时不收
    /// （输出还没取走，返回 `MF_E_NOTACCEPTING`），调用方应保留这一帧稍后重试。
    pub fn try_submit(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: desc 是本栈上的可写结构，texture 由调用方保证存活。
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width != self.config.width || desc.Height != self.config.height {
            return Err(MfEncoderError::TextureSizeMismatch {
                expected_width: self.config.width,
                expected_height: self.config.height,
                actual_width: desc.Width,
                actual_height: desc.Height,
            });
        }
        if desc.Format != DXGI_FORMAT_NV12 {
            return Err(MfEncoderError::UnexpectedTextureFormat { actual: desc.Format });
        }
        if subresource_index >= desc.ArraySize {
            return Err(MfEncoderError::InvalidConfig("NV12 纹理子资源层下标超出纹理数组层数"));
        }

        // 上一帧还在编码器里时不能覆写复用缓冲，直接按背压返回。
        if self.input_in_use {
            return Ok(false);
        }

        // GPU 回读是软件路径的主要额外成本，单独计时。
        let readback_start = Instant::now();
        self.readback.copy_into(texture, subresource_index, &self.input_buffer)?;
        self.copy_back_elapsed += readback_start.elapsed();
        self.copy_back_frames = self.copy_back_frames.saturating_add(1);

        self.submit_cached_input(timestamp_100ns)
    }

    /// 直接把 CPU 内存里的 NV12 帧送进软件编码器。
    ///
    /// GDI 兜底路径已经在 CPU 上完成 BGRA → NV12，这里不再上传纹理、
    /// 再回读一遍，而是把数据直接装进 Media Foundation 内存缓冲区。
    /// 强制关键帧、时间戳、背压语义与纹理路径完全一致。
    pub fn try_submit_nv12(
        &mut self,
        nv12: &[u8],
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        if nv12.len() != self.readback.buffer_size() as usize {
            return Err(MfEncoderError::Nv12SizeMismatch {
                expected: self.readback.buffer_size() as usize,
                actual: nv12.len(),
            });
        }

        // 上一帧还在编码器里时不能覆写复用缓冲。
        if self.input_in_use {
            return Ok(false);
        }

        let buffer = &self.input_buffer;
        // SAFETY: 输入缓冲区在构造时创建，Lock / Unlock 严格配对。
        let mut destination: *mut u8 = std::ptr::null_mut();
        let mut max_len = 0u32;
        // SAFETY: destination / max_len 是本栈输出变量，buffer 在 Unlock 前保持有效。
        if let Err(error) = unsafe { buffer.Lock(&mut destination, Some(&mut max_len), None) } {
            return Err(MfEncoderError::SubmitInput(error));
        }
        if destination.is_null() || max_len < self.readback.buffer_size() {
            // SAFETY: Lock 成功后必须配对 Unlock。
            unsafe { buffer.Unlock()? };
            return Err(MfEncoderError::InputBufferTooSmall {
                needed: self.readback.buffer_size(),
                actual: max_len,
            });
        }

        // SAFETY: 目标缓冲区已确认至少一帧 NV12 字节数，源切片长度已校验。
        let copy_result = unsafe {
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), destination, nv12.len());
            buffer.SetCurrentLength(self.readback.buffer_size())
        };
        // SAFETY: Lock 成功后无论 SetCurrentLength 是否失败都必须配对 Unlock，
        // 不能用 `?` 提前返回把 MF 缓冲区永久留在锁定状态。
        let unlock_result = unsafe { buffer.Unlock() };
        copy_result?;
        unlock_result?;

        self.submit_cached_input(timestamp_100ns)
    }

    /// 把已经填好数据的复用输入样本送进编码器。
    ///
    /// 纹理路径与 CPU 路径共用；调用前必须确认 `input_in_use` 为 false。
    fn submit_cached_input(&mut self, timestamp_100ns: i64) -> Result<bool, MfEncoderError> {
        if self.input_in_use {
            return Ok(false);
        }

        // 强制关键帧必须在 ProcessInput 之前设置。参数类型在不同 MFT 之间
        // 并不统一：Windows 自带的 H264 Encoder MFT 只接受 VT_UI4，
        // 传 VT_BOOL 会返回 E_INVALIDARG（VM 实测）；部分第三方同步 MFT 则相反。
        // 因此先按 VT_UI4 设置，失败后再退回 VT_BOOL。
        let force_keyframe = self.keyframe_requested;
        if force_keyframe && let Some(api) = &self.codec_api {
            // SAFETY: GUID 是 MF 静态常量，VARIANT 在调用期间存活。
            let ui4_result = unsafe {
                api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_u32(FORCE_KEYFRAME_ON))
            };
            if let Err(ui4_error) = ui4_result {
                // SAFETY: 同上，两个 VARIANT 都在调用期间存活。
                let bool_result =
                    unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_bool(true)) };
                if let Err(bool_error) = bool_result {
                    tracing::debug!(
                        %ui4_error,
                        %bool_error,
                        "软件编码器拒绝 VT_UI4 与 VT_BOOL 两种强制关键帧参数"
                    );
                }
            }
        }

        // SAFETY: 输入样本由本结构独占；ProcessInput 返回前不会被覆写。
        let result = unsafe {
            self.input_sample.SetSampleTime(timestamp_100ns)?;
            self.input_sample.SetSampleDuration(self.frame_duration_100ns)?;
            self.mft.ProcessInput(0, &self.input_sample, 0)
        };

        match result {
            Ok(()) => {
                // 同步 MFT 可能持有输入样本，直到输出被取空。
                self.input_in_use = true;
                self.frames_submitted += 1;
                if force_keyframe {
                    self.keyframe_requested = false;
                }
                Ok(true)
            }
            // 同步编码器输出未取走时会拒收；保留关键帧请求，等重试成功再清除。
            Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
            Err(error) => Err(MfEncoderError::SubmitInput(error)),
        }
    }

    /// 取走已经编码完成的码流。
    ///
    /// 同步 MFT 没有事件源，`wait` 参数只为与硬件版接口对齐而保留：
    /// 输入被接收后输出通常已经就绪，直接循环 `ProcessOutput` 即可。
    pub fn poll(&mut self, _wait: Duration) -> Result<Vec<EncodedPacket>, MfEncoderError> {
        let mut packets = Vec::new();
        for _ in 0..MAX_OUTPUTS_PER_POLL {
            let provided_sample = if self.output_provides_samples {
                ManuallyDrop::new(None)
            } else {
                // 输出样本只创建一次，之后每拍把长度清零复用。
                // 软件编码器每拍通常尝试两次 ProcessOutput，旧实现在第二次
                // 「暂时没有输出」前也会先分配一个 4 MB 缓冲，纯属浪费。
                let sample = match self.output_sample.as_ref() {
                    Some(sample) => sample.clone(),
                    None => {
                        let sample = self.create_output_sample()?;
                        self.output_sample = Some(sample.clone());
                        sample
                    }
                };
                // SAFETY: 样本由本结构持有；输出缓冲长度清零后才能重新写入。
                let buffer = unsafe { sample.GetBufferByIndex(0)? };
                unsafe { buffer.SetCurrentLength(0)? };
                ManuallyDrop::new(Some(sample))
            };

            let mut output = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: provided_sample,
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            // SAFETY: output 是长度 1、字段完整的有效数组。
            let result = unsafe { self.mft.ProcessOutput(0, &mut output, &mut status) };

            // 无论成功失败，都要把 ManuallyDrop 里的引用取出来手动释放。
            let produced = unsafe { ManuallyDrop::take(&mut output[0].pSample) };
            unsafe { ManuallyDrop::drop(&mut output[0].pEvents) };

            match result {
                Ok(()) => {
                    let Some(sample) = produced else {
                        // 编码器没有返回样本，继续循环也没有意义。
                        break;
                    };
                    match packet_from_sample(
                        &sample,
                        &self.sequence_header,
                        self.frame_duration_100ns,
                    )? {
                        PacketOutcome::Packet(packet) => {
                            self.packets_emitted += 1;
                            if packet.keyframe {
                                remember_parameter_sets(&mut self.sequence_header, &packet.data);
                                // 关键帧每 5 秒最多一条，debug 级足以复盘 IDR 节奏。
                                tracing::debug!(
                                    bytes = packet.data.len(),
                                    timestamp_100ns = packet.timestamp_100ns,
                                    "软件编码器产出关键帧"
                                );
                            }
                            packets.push(packet);
                        }
                        PacketOutcome::Empty => self.empty_outputs += 1,
                        PacketOutcome::Garbage => self.garbage_outputs += 1,
                    }
                }
                // 正常的「暂时没有输出」，本轮结束。
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    // 已接收的输入全部消费完，复用缓冲可以安全覆写。
                    self.input_in_use = false;
                    break;
                }
                Err(error) => {
                    return Err(MfEncoderError::ProcessOutput {
                        frames_submitted: self.frames_submitted,
                        packets_emitted: self.packets_emitted,
                        provides_samples: self.output_provides_samples,
                        buffer_size: self.output_buffer_size,
                        source: error,
                    });
                }
            }
        }
        Ok(packets)
    }

    /// 创建编码器输出用的样本；仅在编码器不自带样本时调用。
    fn create_output_sample(&self) -> Result<IMFSample, MfEncoderError> {
        // SAFETY: 缓冲区大小取自编码器的 GetOutputStreamInfo。
        unsafe {
            let sample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(self.output_buffer_size)?;
            sample.AddBuffer(&buffer)?;
            Ok(sample)
        }
    }

    /// 把 NV12 纹理回读到 CPU，并装进新建的 Media Foundation 缓冲区。
    ///
    /// 公开给硬件兼容探针复用：AMD 硬件 MFT 收纹理会吐无效样本，
    /// 需要先用同一条回读路径把 NV12 取到 CPU，再按内存样本送帧。
    pub fn copy_texture_to_memory_buffer(
        &self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
    ) -> Result<IMFMediaBuffer, MfEncoderError> {
        self.readback.copy_to_buffer(texture, subresource_index)
    }
}

/// 创建可复用的输入样本及其 MF 缓冲区。
///
/// 返回的 `sample` 持有 `buffer`，两个 COM 接口都必须在编码器生命周期内保持有效。
/// 只分配一次，后续每帧只改时间戳与缓冲区长度，避免反复分配数 MB 内存。
fn create_input_sample(size: u32) -> Result<(IMFSample, IMFMediaBuffer), MfEncoderError> {
    // SAFETY: size 由配置计算且已校验可放进 u32；创建出的样本与缓冲区
    // 由调用方独占持有，AddBuffer 成功后样本引用计数保证缓冲区存活。
    unsafe {
        let sample = MFCreateSample()?;
        let buffer = MFCreateMemoryBuffer(size)?;
        sample.AddBuffer(&buffer)?;
        Ok((sample, buffer))
    }
}
/// 按宽高计算一帧 NV12 的字节数，并检查能否放进 `u32`。
fn nv12_buffer_size_for(width: u32, height: u32) -> Result<u32, MfEncoderError> {
    let pixels = width as u64 * height as u64;
    let bytes = pixels * NV12_SIZE_NUMERATOR / NV12_SIZE_DENOMINATOR;
    u32::try_from(bytes)
        .map_err(|_| MfEncoderError::InvalidConfig("NV12 帧尺寸超出 32 位缓冲区上限"))
}

/// 计算一帧 NV12 的字节数，并检查能否放进 `u32`。
/// 仅测试使用：生产代码直接调用 `nv12_buffer_size_for`。
#[cfg(test)]
fn nv12_buffer_size(config: &MfEncoderConfig) -> Result<u32, MfEncoderError> {
    nv12_buffer_size_for(config.width, config.height)
}

/// 创建 CPU 可读的 NV12 暂存纹理。
fn create_staging_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, MfEncoderError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        // STAGING 纹理不参与渲染/着色，只用于 CPU 读取，因此 BindFlags 必须为 0。
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: device 有效，描述指向栈上数据。
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    texture.ok_or(MfEncoderError::InvalidConfig("创建 NV12 暂存纹理失败"))
}

/// 配置单个软件候选编码器。
///
/// 顺序（实测硬约束）：ICodecAPI 参数必须在 `SetOutputType` **之前**设置。
/// 系统自带 `mfH264Enc.dll` 在类型协商时就按当时生效的码控参数预建内部帧池；
/// 先协商后设参数会让帧池按默认 UnconstrainedVBR 建立，3440x1440 预占 1244 MB。
/// 改成先设参数后，同分辨率降到 284 MB（4.4 倍）。
fn configure_candidate(
    activate: &IMFActivate,
    config: MfEncoderConfig,
) -> Result<ConfiguredSoftwareEncoder, MfEncoderError> {
    let encoder_name = activate_name(activate);
    // SAFETY: activate 由 MFTEnumEx 返回且在本函数内保持存活。
    let mft: IMFTransform = unsafe { activate.ActivateObject()? };

    // 关键：ICodecAPI 必须在类型协商前设置，否则编码器按默认值预分配内部缓冲池。
    let codec_api: Option<ICodecAPI> = mft.cast().ok();
    apply_codec_options(codec_api.as_ref(), &config, &encoder_name);
    // 写入后立刻回读一次，确认编码器不是「返回成功但悄悄丢掉参数」。
    log_codec_readback(codec_api.as_ref(), &encoder_name, "类型协商前");

    let (output_type, profile) = set_output_type(&mft, &config, &encoder_name)?;
    set_input_type(&mft, &config, &encoder_name)?;
    // 实测（本机 mfH264Enc）：AVEncNumWorkerThreads 在类型协商前写入能回读到设定值，
    // 但协商完成后回读变成 0，说明协商过程把线程数重置了；只写一次等于没设。
    // 因此协商后必须补写一次，再用下面的回读确认最终生效值。
    if let Some(api) = codec_api.as_ref() {
        set_codec_u32(
            api,
            &CODECAPI_AVEncNumWorkerThreads,
            software_encoder_worker_threads(),
            &encoder_name,
            "编码工作线程数(协商后补写)",
        );
    }
    // 再回读一次：只有协商后的值才代表真正跑编码时生效的配置。
    log_codec_readback(codec_api.as_ref(), &encoder_name, "类型协商后");

    // 输出流信息决定我们要不要自己准备样本缓冲区。
    let stream_info = unsafe { mft.GetOutputStreamInfo(0)? };
    // 与 ryl 的写法对齐：PROVIDES_SAMPLES 表示「必须由编码器分配样本」，
    // CAN_PROVIDE_SAMPLES 表示「编码器也能自己分配」；两者任一成立都交给编码器，
    // 避免我们自建样本的缓冲区尺寸与驱动预期不一致。
    let output_provides_samples = stream_info.dwFlags
        & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)
        != 0;
    // 个别 MFT 的 cbSize 为 0；不自带样本时必须给一个可用的兜底大小。
    let output_buffer_size =
        if stream_info.cbSize > 0 { stream_info.cbSize } else { DEFAULT_OUTPUT_BUFFER_BYTES };

    let sequence_header = read_sequence_header(&output_type);

    // SAFETY: 两条消息的 wParam 必须为 0，此时类型协商已经完成。
    unsafe {
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }

    Ok(ConfiguredSoftwareEncoder {
        mft,
        codec_api,
        output_provides_samples,
        output_buffer_size,
        sequence_header,
        encoder_name,
        profile,
    })
}

/// 设置输出类型：优先 Main，失败再试 High。
fn set_output_type(
    mft: &IMFTransform,
    config: &MfEncoderConfig,
    encoder_name: &str,
) -> Result<(IMFMediaType, u32), MfEncoderError> {
    let output_type = build_output_type(config, H264_PROFILE_MAIN)?;
    // SAFETY: 输出类型由本函数持有，流编号 0 是视频编码器的固定输出流。
    match unsafe { mft.SetOutputType(0, &output_type, 0) } {
        Ok(()) => Ok((output_type, H264_PROFILE_MAIN)),
        Err(main_error) => {
            tracing::debug!(
                encoder = %encoder_name,
                %main_error,
                "软件编码器不接受 Main Profile，尝试 High Profile"
            );
            let output_type = build_output_type(config, H264_PROFILE_HIGH)?;
            unsafe { mft.SetOutputType(0, &output_type, 0)? };
            Ok((output_type, H264_PROFILE_HIGH))
        }
    }
}

/// 构造 H.264 输出媒体类型。
fn build_output_type(
    config: &MfEncoderConfig,
    profile: u32,
) -> Result<IMFMediaType, MfEncoderError> {
    // SAFETY: MFCreateMediaType 只分配一个空媒体类型，不访问外部内存。
    let media_type = unsafe { MFCreateMediaType()? };
    // SAFETY: 属性键都是 MF 静态 GUID，媒体类型由本函数持有。
    unsafe {
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        media_type.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)?;
        media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        media_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
        media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(config.width, config.height))?;
        media_type.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(config.fps, 1))?;
        media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_pair(1, 1))?;
    }
    Ok(media_type)
}

/// 设置输入类型：NV12 + BT.709 有限范围。
///
/// 部分软件编码器不接受媒体类型里的色彩属性；失败时不带色彩属性再试一次，
/// 保证兜底路径优先「能编码」，色彩声明只是锦上添花。
fn set_input_type(
    mft: &IMFTransform,
    config: &MfEncoderConfig,
    encoder_name: &str,
) -> Result<(), MfEncoderError> {
    let input_type = build_input_type(config, true)?;
    // SAFETY: 输入类型由本函数持有，流编号 0 是固定输入流。
    match unsafe { mft.SetInputType(0, &input_type, 0) } {
        Ok(()) => Ok(()),
        Err(color_error) => {
            tracing::debug!(
                encoder = %encoder_name,
                %color_error,
                "软件编码器不接受色彩属性，改用不带色彩声明的 NV12 类型"
            );
            let input_type = build_input_type(config, false)?;
            unsafe { mft.SetInputType(0, &input_type, 0)? };
            Ok(())
        }
    }
}

/// 构造 NV12 输入媒体类型；`with_color` 控制是否写入 BT.709 有限范围声明。
fn build_input_type(
    config: &MfEncoderConfig,
    with_color: bool,
) -> Result<IMFMediaType, MfEncoderError> {
    // SAFETY: 只分配空媒体类型，不访问外部内存。
    let media_type = unsafe { MFCreateMediaType()? };
    // SAFETY: 属性键都是 MF 静态 GUID，媒体类型由本函数持有。
    unsafe {
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(config.width, config.height))?;
        media_type.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(config.fps, 1))?;
        media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_pair(1, 1))?;
        media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if with_color {
            // 必须与 Nv12Converter 的输出一致，否则 master 侧会偏色。
            media_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            media_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            media_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            media_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        }
    }
    Ok(media_type)
}

/// 写入软件编码器的高级参数；全部是 best-effort，失败只记 debug。
fn apply_codec_options(api: Option<&ICodecAPI>, config: &MfEncoderConfig, encoder_name: &str) {
    let Some(api) = api else {
        tracing::warn!(
            encoder = %encoder_name,
            "软件编码器未实现 ICodecAPI，码率与低延迟参数可能不生效"
        );
        return;
    };

    // 编码复杂度拉到最快档：弱 CPU 上这是 30 fps 目标能否成立的关键。
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonQualityVsSpeed,
        QUALITY_VS_SPEED_FASTEST,
        encoder_name,
        "编码速度档位",
    );

    // 编码线程数：这里先写一次，让编码器在类型协商时按多线程预留内部结构。
    // 注意它会在协商过程中被重置为 0，configure_candidate 里必须再补写一次
    // （见该函数内的回读证据），否则实际仍按单线程跑。
    set_codec_u32(
        api,
        &CODECAPI_AVEncNumWorkerThreads,
        software_encoder_worker_threads(),
        encoder_name,
        "编码工作线程数",
    );

    // 低延迟模式：要求编码器不要建立多帧前瞻队列。
    let low_latency = variant_bool(true);
    // SAFETY: GUID 是 MF 静态常量，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVEncCommonLowLatency, &low_latency) } {
        tracing::debug!(encoder = %encoder_name, %error, "编码器不支持低延迟开关，继续");
    }
    // 码率控制模式必须显式指定：Windows 自带软件编码器的默认值是
    // 「不受约束的 VBR」。真正决定帧池大小的是设置时机（见 configure_candidate）：
    // CBR 等参数必须赶在 SetOutputType 之前写入，否则按默认值建池后改参数也不再生效。
    // 这些参数单独在类型协商后设置时回读有效，但不会缩小已经建好的帧池。
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonRateControlMode,
        RATE_CONTROL_CBR,
        encoder_name,
        "码控模式(CBR)",
    );
    // 实时模式只接受 VT_BOOL；用 VT_UI4 会被系统编码器拒绝。
    let real_time = variant_bool(true);
    // SAFETY: GUID 是 MF 静态常量，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVEncCommonRealTime, &real_time) } {
        tracing::debug!(
            encoder = %encoder_name,
            %error,
            "编码器不支持实时模式，继续"
        );
    }
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonMaxBitRate,
        config.bitrate_bps,
        encoder_name,
        "最大码率",
    );
    // BufferSize 的单位是比特：码率 × 缓冲时长（秒）。
    let buffer_bits = config.bitrate_bps.saturating_mul(RATE_CONTROL_BUFFER_MS) / MILLIS_PER_SECOND;
    set_codec_u32(api, &CODECAPI_AVEncCommonBufferSize, buffer_bits, encoder_name, "码控缓冲");
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonMeanBitRate,
        config.bitrate_bps,
        encoder_name,
        "平均码率",
    );
    set_codec_u32(api, &CODECAPI_AVEncMPVGOPSize, DEFAULT_GOP_SIZE, encoder_name, "GOP 上限");
    set_codec_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0, encoder_name, "B 帧数量");

    // 低延迟模式必须用 VT_BOOL；用 VT_UI4 会被部分 MFT 拒绝。
    let value = variant_bool(true);
    // SAFETY: GUID 是 MF 静态常量，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVLowLatencyMode, &value) } {
        tracing::debug!(
            encoder = %encoder_name,
            %error,
            "软件编码器不支持低延迟模式，继续"
        );
    }
}

/// 回读一个 VT_UI4 类型的编码参数；不支持时返回错误由调用方决定怎么记。
fn read_codec_u32(api: &ICodecAPI, key: &windows::core::GUID) -> windows::core::Result<u32> {
    // SAFETY: key 指向静态 GUID；GetValue 返回的 VARIANT 由本函数持有，
    // VariantToUInt32 只做只读转换，不接管所有权。
    let value = unsafe { api.GetValue(key) }?;
    // SAFETY: value 由 GetValue 填充且在本行内保持存活。
    unsafe { VariantToUInt32(&value) }
}

/// 回读一个 VT_BOOL 类型的编码参数。
fn read_codec_bool(api: &ICodecAPI, key: &windows::core::GUID) -> windows::core::Result<bool> {
    // SAFETY: 同上，VARIANT 由本函数持有。
    let value = unsafe { api.GetValue(key) }?;
    // SAFETY: value 由 GetValue 填充；BOOL 非零即真。
    unsafe { VariantToBoolean(&value) }.map(|flag| flag.as_bool())
}

/// 把关键编码参数回读出来打日志，用于区分「参数没生效」与「编码器本身慢」。
///
/// `SetValue` 返回 S_OK 只表示编码器接受了写入请求，不代表它真的采用该值：
/// 系统自带 MFT 对不支持的属性可能静默忽略，也可能在类型协商时重置。
fn log_codec_readback(api: Option<&ICodecAPI>, encoder_name: &str, stage: &str) {
    let Some(api) = api else {
        return;
    };
    // 每项单独容错：某个属性不支持不应该影响其余属性的回读。
    let worker_threads =
        read_codec_u32(api, &CODECAPI_AVEncNumWorkerThreads).map(Some).unwrap_or(None);
    let quality_vs_speed =
        read_codec_u32(api, &CODECAPI_AVEncCommonQualityVsSpeed).map(Some).unwrap_or(None);
    let rate_control =
        read_codec_u32(api, &CODECAPI_AVEncCommonRateControlMode).map(Some).unwrap_or(None);
    let gop_size = read_codec_u32(api, &CODECAPI_AVEncMPVGOPSize).map(Some).unwrap_or(None);
    let max_bitrate =
        read_codec_u32(api, &CODECAPI_AVEncCommonMaxBitRate).map(Some).unwrap_or(None);
    let real_time = read_codec_bool(api, &CODECAPI_AVEncCommonRealTime).map(Some).unwrap_or(None);
    let low_latency = read_codec_bool(api, &CODECAPI_AVLowLatencyMode).map(Some).unwrap_or(None);

    tracing::info!(
        encoder = %encoder_name,
        stage = stage,
        // None 表示该属性不被编码器支持（GetValue 直接失败）。
        worker_threads = ?worker_threads,
        quality_vs_speed = ?quality_vs_speed,
        rate_control_mode = ?rate_control,
        gop_size = ?gop_size,
        max_bitrate = ?max_bitrate,
        real_time = ?real_time,
        low_latency = ?low_latency,
        "软件编码器参数回读"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 自适应线程数必须落在编码器可接受的区间内，避免 1 核虚机拿到 0 或超大值。
    #[test]
    fn worker_threads_stay_in_supported_range() {
        let threads = software_encoder_worker_threads();
        assert!(
            (SOFTWARE_ENCODER_WORKER_THREADS_MIN..=SOFTWARE_ENCODER_WORKER_THREADS_MAX)
                .contains(&threads),
            "线程数 {threads} 超出允许区间"
        );
    }

    /// 1920x1080 的 NV12 应为 1920*1080*3/2 = 3,110,400 字节。
    #[test]
    fn nv12_buffer_size_matches_formula() {
        let config = MfEncoderConfig::new(1920, 1080, 30, 8_000_000);
        assert_eq!(nv12_buffer_size(&config).ok(), Some(3_110_400));
    }

    /// 3440x1440 的 NV12 约为 7.4 MiB，必须落在 u32 范围内。
    #[test]
    fn nv12_buffer_size_handles_ultrawide() {
        let config = MfEncoderConfig::new(3440, 1440, 30, 8_000_000);
        assert_eq!(nv12_buffer_size(&config).ok(), Some(7_430_400));
    }
}
