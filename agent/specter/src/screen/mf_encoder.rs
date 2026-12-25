//! Media Foundation 硬件 H.264 编码器（S6）。
//!
//! 输入是 `Nv12Converter` 产出的 D3D11 NV12 纹理，输出是 Annex-B 码流。
//! 默认链路：DXGI 复制 → GPU 转 NV12 → 12 张独立 2D NV12 纹理池
//! （`RENDER_TARGET | SHADER_RESOURCE`）→ `MFCreateDXGISurfaceBuffer` 显存直通
//! 硬件编码；[`MfH264Encoder::new_cpu_input`] 保留为显式回读/看门狗降级路径
//! （NV12 回读到 CPU 后再进硬件编码器）。
//!
//! 历史记录：旧实现只准备 3 张未带 `SHADER_RESOURCE` 的 2D 纹理时，本机
//! AMD Radeon RX 580 + AMDh264Encoder 直读显存会输出全 0xFF 无效样本；
//! 对齐旧 C++ FFmpeg hwframe 池（12 张独立纹理 + `SHADER_RESOURCE`）后，
//! 本机 1080p60 动态画面实测零拷贝稳定出流、垃圾帧为 0。
//!
//! 与 `DxgiCapture` / `Nv12Converter` 的配合约束：
//! - 只支持主屏，分辨率由采集器决定；
//! - 编码器是异步 MFT，靠事件驱动：先收到 `METransformNeedInput` 才能送帧，
//!   收到 `METransformHaveOutput` 才去取码流；
//! - 不允许发 `MFT_MESSAGE_COMMAND_FLUSH`。Spike G 实测在预热阶段发 FLUSH
//!   会让部分驱动连续返回 `0x8000FFFF`（灾难性故障），整条流水线作废。
//!
//! 关于「零拷贝」：显存直读理论上可以省掉回读，但当前 AMD 驱动的
//! 硬件 MFT 在这条路径上产不出有效码流。回读成本实测约 2.2~2.7 ms/帧，
//! 换来的是稳定可用的硬件编码，因此作为默认路径。
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncCommonRealTime, CODECAPI_AVEncH264CABACEnable,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoEncodeQP,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP,
    CODECAPI_AVEncVideoUsage, CODECAPI_AVLowLatencyMode, CODECAPI_AVScenarioInfo, ICodecAPI,
    IMFActivate, IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformHaveOutput,
    METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_EVENT_FLAG_NO_WAIT, MF_LOW_LATENCY, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFNominalRange_16_235, MFSTARTUP_FULL, MFSampleExtension_CleanPoint, MFShutdown, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4, VariantToBoolean,
    VariantToUInt32,
};
use windows::core::Interface;

use super::mf_software_encoder::Nv12Readback;

/// Media Foundation 的时间单位是 100 纳秒，一秒等于 1000 万个单位。
const TIME_UNITS_PER_SECOND: i64 = 10_000_000;

/// 默认编码帧率。桌面流默认 60 帧，硬件编码器下拖动与滚动更流畅，
/// 仍可通过 2590 启动载荷或环境变量按需下调到 30 fps。
pub const DEFAULT_FPS: u32 = 60;

/// 默认平均码率，单位 bit/s（8 Mbps）。
///
/// 本机 RX 580 的 AMDh264Encoder 在动态画面下实测会按 mean/max 码率目标收敛
/// （2 Mbps → 2.10 Mbps、9.98 Mbps → 9.87 Mbps、20 Mbps → 19.77 Mbps），
/// 自适应码率可以据此调节带宽。桌面文字场景下 8 Mbps 的 H.264 足够清晰；
/// 后续可由服务端按网络状况下发。
pub const DEFAULT_BITRATE_BPS: u32 = 8_000_000;

/// 允许的最大帧率。超过 240 没有实际意义，也容易触发驱动拒绝。
const MAX_FPS: u32 = 240;

/// GOP 兜底长度（帧）。这里设得很大，让关键帧只由显式请求触发：
/// 丢帧后由上层调用 `request_keyframe()`，避免固定周期插入大帧浪费带宽。
pub(crate) const DEFAULT_GOP_SIZE: u32 = 600;

/// 输入缓冲池容量的环境变量名：`SPECTER_INPUT_BUFFER_POOL`。
///
/// `N>=1` 建 N 块缓冲轮转复用；`0` 表示每帧新建一块。
/// 未设置时使用 [`DEFAULT_INPUT_BUFFER_POOL`]。
const INPUT_BUFFER_POOL_ENV: &str = "SPECTER_INPUT_BUFFER_POOL";

/// 默认输入缓冲池容量。
///
/// 与合成探针的 4 缓冲轮转保持一致：异步 MFT 只保证「输入队列有空位」，
/// 单块缓冲原地覆写可能让编码器读到半新半旧的数据。
const DEFAULT_INPUT_BUFFER_POOL: usize = 4;

/// 输入缓冲池容量上限，防止环境变量写错把内存吃光
/// （3440x1440 一块 NV12 缓冲约 7.4 MB，16 块约 119 MB）。
const MAX_INPUT_BUFFER_POOL: usize = 16;

/// 输入缓冲抽检开关的环境变量名：`SPECTER_PROBE_INPUT_BYTES`。
///
/// 打开后每次 `ProcessInput` 之前锁定输入缓冲，统计长度、前若干字节、
/// 0xFF 占比与首行均值。仅用于定位「垃圾码流来自输入还是编码器」，默认关闭。
const PROBE_INPUT_BYTES_ENV: &str = "SPECTER_PROBE_INPUT_BYTES";

/// 抽检时打印的头部字节数：够看清是否为 Annex-B 起始码或整块 0xFF。
const PROBE_HEAD_BYTES: usize = 32;

/// 抽检抽样步长（字节）：整块 NV12 约 7.4 MB，逐字节统计会拖慢送帧节拍，
/// 用质数步长抽样既覆盖全块又不影响帧率。
const PROBE_SAMPLE_STRIDE: usize = 977;

/// 抽检首行时统计的字节数：只取一行开头，代表亮度平面顶部的取值水平。
const PROBE_HEAD_ROW_BYTES: usize = 4096;
/// 原始样本内容采样字节数（TEMP 诊断用）：16 字节足以覆盖 4 字节起始码 + NAL 头。
const RAW_HEAD_BYTES: usize = 16;

/// 读取并校验输入缓冲池容量。
fn input_buffer_pool_size() -> usize {
    let raw = match std::env::var(INPUT_BUFFER_POOL_ENV) {
        Ok(value) => value,
        Err(_) => return DEFAULT_INPUT_BUFFER_POOL,
    };
    match raw.trim().parse::<usize>() {
        Ok(value) if value <= MAX_INPUT_BUFFER_POOL => value,
        Ok(value) => {
            tracing::warn!(
                value,
                max = MAX_INPUT_BUFFER_POOL,
                "输入缓冲池容量超出上限，按上限处理"
            );
            MAX_INPUT_BUFFER_POOL
        }
        Err(error) => {
            tracing::warn!(%error, raw, "输入缓冲池容量解析失败，使用默认值");
            DEFAULT_INPUT_BUFFER_POOL
        }
    }
}

/// 判断输入缓冲抽检是否打开。
///
/// 与文件里其他诊断开关一致，只看环境变量是否存在；改开关要重启进程。
fn probe_input_bytes_enabled() -> bool {
    std::env::var_os(PROBE_INPUT_BYTES_ENV).is_some()
}

/// 抽检一帧输入缓冲的可观测特征。
///
/// 调用点在 `ProcessInput` 之前，读到的就是本帧 `copy_into` 刚写好的内容。
/// 关注三件事：当前长度是否等于整块 NV12 尺寸（否则说明 `SetCurrentLength`
/// 没生效）、头部是否是全 0xFF（未初始化内存）、首行均值是否落在合理范围
/// （纯黑桌面 Y 应在 16~20 附近）。
///
/// Lock / Unlock 成对出现；抽检失败只记日志，不阻断编码。
fn probe_input_buffer(buffer: &IMFMediaBuffer, sequence: u64) {
    let mut data: *mut u8 = std::ptr::null_mut();
    let mut max_len = 0u32;
    let mut current_len = 0u32;
    // SAFETY: data / max_len / current_len 都是本栈变量，buffer 由调用方持有。
    if let Err(error) =
        unsafe { buffer.Lock(&mut data, Some(&mut max_len), Some(&mut current_len)) }
    {
        tracing::warn!(%error, sequence, "输入缓冲抽检：Lock 失败");
        return;
    }

    // SAFETY: 以下读取都限制在 [data, data + current_len) 内；函数返回前必 Unlock。
    unsafe {
        if data.is_null() || current_len == 0 {
            let _ = buffer.Unlock();
            tracing::warn!(sequence, current_len, max_len, "输入缓冲抽检：空缓冲或空指针");
            return;
        }
        let len = current_len as usize;
        let bytes = std::slice::from_raw_parts(data, len);

        // 头部十六进制：一眼区分 Annex-B（00 00 00 01）、全 FF、全 0。
        let head_len = len.min(PROBE_HEAD_BYTES);
        let mut head = String::with_capacity(head_len * 2);
        {
            use std::fmt::Write as _;
            for byte in &bytes[..head_len] {
                let _ = write!(head, "{byte:02x}");
            }
        }

        // 全块抽样：0xFF 占比与均值，判断整块是否未初始化。
        let mut sampled = 0usize;
        let mut ff_count = 0usize;
        let mut sum = 0u64;
        let mut index = 0usize;
        while index < len {
            let value = bytes[index];
            sampled += 1;
            if value == 0xFF {
                ff_count += 1;
            }
            sum += u64::from(value);
            index += PROBE_SAMPLE_STRIDE;
        }

        // 首行均值：桌面纯黑时亮度应接近有限范围下限，全 FF 则明显异常。
        let row_len = len.min(PROBE_HEAD_ROW_BYTES);
        let mut row_sum = 0u64;
        for byte in &bytes[..row_len] {
            row_sum += u64::from(*byte);
        }

        tracing::info!(
            sequence,
            len,
            max_len,
            ff_ratio = ff_count as f64 / sampled as f64,
            mean = sum as f64 / sampled as f64,
            head_row_mean = row_sum as f64 / row_len as f64,
            head = %head,
            "输入缓冲抽检"
        );

        let _ = buffer.Unlock();
    }
}

/// `eAVEncCommonRateControlMode_CBR`：请求固定码率模式。
///
/// 取值来自 Windows SDK `codecapi.h` 的 `eAVEncCommonRateControlMode` 枚举。
/// 本机 RX 580 实测（2580x1080@60 动态全屏画面、6 秒窗口）：AMDh264Encoder
/// 的 MeanBitRate/MaxBitRate 实际生效，2 Mbps → 2.10 Mbps、9.98 Mbps →
/// 9.87 Mbps、20 Mbps → 19.77 Mbps；PeakConstrainedVBR(1)/LowDelayVBR(4)
/// 也能收敛到目标。此前「码率设置无效」的结论是在静止桌面/重复帧下测的：
/// 那种场景本来就没有新画面可编码，码流大小与目标码率无关。
const RATE_CONTROL_CBR: u32 = 0;

/// 码控缓冲区时长，单位毫秒。
///
/// 取值 1 秒：足够平滑帧间码率波动，又不会让首帧积压过多比特。
const RATE_CONTROL_BUFFER_MS: u32 = 1000;

/// 每秒毫秒数，用于比特与毫秒之间的换算。
const MILLIS_PER_SECOND: u32 = 1000;

/// `CODECAPI_AVEncCommonQualityVsSpeed` 的取值：**0 = 最偏向速度，100 = 最偏向画质**。
///
/// 方向与直觉相反：数值越小越快。本机 RX 580（Polaris VCE）实测，
/// 3440x1440 合成滚动画面、3 秒采样、每档位稳定后的结果：
/// - 0 / 10 → 约 25.7 fps，约 139 Mbps；
/// - 30 / 50 → 约 23.3 fps，约 124 Mbps；
/// - 100    → 约 14.7 fps，约 80 Mbps。
///
/// 1920x1080 在 0 档约 56.3 fps，640x360 在 0 档约 249 fps。
/// 档位呈台阶式（0 与 10 同档），不是连续可调；屏幕共享不需要离线画质，
/// 取最快档把算力换成帧率。
///
/// 上表是 16 ms 推流切片时期的读数：每拍只够交一帧，把编码器真实吞吐
/// 量化压低了。切片改为 4 ms 后，3440x1440 在 0 档实测编码侧 34.8 fps
/// （端到端 30.3 fps），编码器本身足以支撑 30 fps。
const QUALITY_VS_SPEED_FASTEST: u32 = 0;

/// H.264 High Profile 的 `MF_MT_MPEG2_PROFILE` 取值。
pub(crate) const H264_PROFILE_HIGH: u32 = 100;

/// H.264 Main Profile 的取值，High 不被支持时回退。
pub(crate) const H264_PROFILE_MAIN: u32 = 77;

/// `CODECAPI_AVScenarioInfo` 的「显示远程」场景值，提示驱动走低延迟模式。
///
/// **默认不启用**：本机 RX 580（Polaris VCE，AMDh264Encoder）实测，设置该值后
/// 桌面抓屏输入（3440x1440，3 秒采样）会交出 37/78 到 49/78 条「整块 0xFF +
/// 尾字节 0x80」的垃圾样本，有效码流只有 13.7 fps；不设置同样参数则是
/// 118/118 合法、0 垃圾、39.3 fps。合成画面输入下设置该值不产生垃圾（57.0 fps），
/// 说明是「显示远程场景 × 真实抓屏输入」的驱动组合缺陷。
/// 需要复测其他驱动时用环境变量 `SPECTER_MF_SCENARIO=1` 重新打开。
const SCENARIO_DISPLAY_REMOTING: u32 = 1;

/// H.264 NAL 类型：IDR 切片（随机访问帧）。
const NAL_TYPE_IDR: u8 = 5;

/// H.264 NAL 类型：序列参数集 SPS。
const NAL_TYPE_SPS: u8 = 7;

/// H.264 NAL 类型：图像参数集 PPS。
const NAL_TYPE_PPS: u8 = 8;

/// NAL 头里类型字段的掩码，低 5 位。
const NAL_TYPE_MASK: u8 = 0x1F;

/// Annex-B 三字节起始码的长度。
const START_CODE_LEN_3: usize = 3;

/// Annex-B 四字节起始码的长度。
const START_CODE_LEN_4: usize = 4;

/// 枚举可用媒体类型的上限，防止驱动返回异常时死循环。
pub(crate) const MAX_MEDIA_TYPE_CANDIDATES: u32 = 32;

/// 等待编码器事件时的轮询间隔。
///
/// GetEvent 本身是阻塞调用，必须传 MF_EVENT_FLAG_NO_WAIT 才符合轮询语义；
/// 1 毫秒轮询在 30 帧场景下开销可以忽略，又能及时响应。
const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// 读取编码器友好名称的缓冲区长度（UTF-16 码元）。
const ENCODER_NAME_BUFFER_LEN: usize = 256;

/// 编码器启动参数。
#[derive(Debug, Clone, Copy)]
pub struct MfEncoderConfig {
    /// 编码宽度（像素），必须与输入 NV12 纹理一致，且为偶数。
    pub width: u32,
    /// 编码高度（像素），必须与输入 NV12 纹理一致，且为偶数。
    pub height: u32,
    /// 目标帧率（帧/秒），用于写媒体类型和每帧时长。
    pub fps: u32,
    /// 目标平均码率（bit/s）。
    pub bitrate_bps: u32,
}

impl MfEncoderConfig {
    /// 构造配置；是否合法由 `new` 统一校验。
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Self {
        Self { width, height, fps, bitrate_bps }
    }

    /// 校验参数。
    ///
    /// NV12 的色度平面是亮度平面的一半，宽高必须是偶数；
    /// 帧率为 0 会导致除零，码率为 0 会让部分驱动拒绝配置。
    pub(crate) fn validate(&self) -> Result<(), MfEncoderError> {
        if self.width == 0 || self.height == 0 {
            return Err(MfEncoderError::InvalidConfig("宽高不能为 0"));
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(MfEncoderError::InvalidConfig("NV12 要求宽高都是偶数"));
        }
        if self.fps == 0 || self.fps > MAX_FPS {
            return Err(MfEncoderError::InvalidConfig("帧率必须在 1..=240 之间"));
        }
        if self.bitrate_bps == 0 {
            return Err(MfEncoderError::InvalidConfig("码率不能为 0"));
        }
        Ok(())
    }

    /// 每帧时长，单位 100 纳秒。
    pub(crate) fn frame_duration_100ns(&self) -> i64 {
        TIME_UNITS_PER_SECOND / self.fps as i64
    }
}

/// 编码器输出的一段 Annex-B 码流。
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    /// 码流字节；关键帧可能已由编码器拼上 SPS/PPS。
    pub data: Vec<u8>,
    /// 该帧的显示时间戳，单位 100 纳秒。
    pub timestamp_100ns: i64,
    /// 该帧的时长，单位 100 纳秒。
    pub duration_100ns: i64,
    /// 是否为关键帧（IDR），上层可据此决定是否可独立解码。
    pub keyframe: bool,
}

/// 一次 `ProcessOutput` 结果的分类。
///
/// 硬件 MFT 在两种情况下会「成功但没有码流」：重复画面被 VCE 跳过
/// （样本为空），以及驱动预热期吐出未初始化垃圾（有字节但缺 Annex-B
/// 起始码）。两者都必须从在途计数里扣掉，但成因不同；分开计数才能
/// 判断是「画面静止」还是「驱动还没热起来」。
pub(crate) enum PacketOutcome {
    /// 正常产出的一段 Annex-B 码流。
    Packet(EncodedPacket),
    /// 样本为空：编码器主动不输出，属于正常行为。
    Empty,
    /// 样本有数据但不是合法 Annex-B 码流：驱动垃圾输出，必须丢弃。
    Garbage,
}

/// 编码器错误。
#[derive(Debug, thiserror::Error)]
pub enum MfEncoderError {
    /// 直接透传 Windows / Media Foundation 的 HRESULT。
    #[error("Media Foundation 调用失败: {0}")]
    Windows(#[from] windows::core::Error),

    /// 配置参数不合法。
    #[error("编码器配置非法: {0}")]
    InvalidConfig(&'static str),

    /// 机器上没有可用的 H.264 编码器，或硬/软件候选全部配置失败。
    #[error("没有可用的 H.264 编码器（最后一次失败：{last_error}）")]
    NoUsableEncoder {
        /// 最后一个候选编码器的失败原因，便于现场定位。
        last_error: String,
    },

    /// 机器上没有可用的软件 H.264 编码器，或全部软件候选配置失败。
    #[error("没有可用的软件 H.264 编码器（最后一次失败：{last_error}）")]
    NoUsableSoftwareEncoder {
        /// 最后一个软件候选编码器的失败原因，便于现场定位。
        last_error: String,
    },

    /// GPU 回读到 CPU 时映射指针为空，通常是设备失效或驱动拒绝。
    #[error("回读 NV12 纹理失败：{stage} 返回空指针")]
    ReadbackNull {
        /// 出错的阶段（Map / Lock），用于区分是驱动还是缓冲区问题。
        stage: &'static str,
    },

    /// 编码器要求的输入缓冲区小于一帧 NV12 的大小。
    #[error("输入缓冲区不足：需要 {needed} 字节，实际 {actual} 字节")]
    InputBufferTooSmall {
        /// 一帧 NV12 的字节数。
        needed: u32,
        /// Media Foundation 缓冲区实际可写字节数。
        actual: u32,
    },

    /// 直接提交 CPU NV12 时，帧长度与编码器输入缓冲区不一致。
    #[error("CPU NV12 帧长度不符：期望 {expected} 字节，实际 {actual} 字节")]
    Nv12SizeMismatch {
        /// 编码器输入缓冲区应有的字节数。
        expected: usize,
        /// 调用方实际传入的字节数。
        actual: usize,
    },

    /// 输入纹理尺寸与配置不一致。
    #[error(
        "输入纹理尺寸不符：期望 {expected_width}x{expected_height}，实际 {actual_width}x{actual_height}"
    )]
    TextureSizeMismatch {
        /// 配置里的宽度。
        expected_width: u32,
        /// 配置里的高度。
        expected_height: u32,
        /// 纹理实际宽度。
        actual_width: u32,
        /// 纹理实际高度。
        actual_height: u32,
    },

    /// 输入纹理格式不是 NV12。
    #[error("输入纹理格式不是 NV12，实际格式值 {actual:?}")]
    UnexpectedTextureFormat {
        /// 实际 DXGI 格式，调试时打印用。
        actual: DXGI_FORMAT,
    },

    /// 把 NV12 样本送进编码器（ProcessInput）失败。
    #[error("送帧失败（ProcessInput）: {0}")]
    SubmitInput(#[source] windows::core::Error),

    /// 从编码器取码流（ProcessOutput）失败。
    #[error(
        "取码流失败（ProcessOutput，已送 {frames_submitted} 帧、已出 {packets_emitted} 段，\
         自带样本={provides_samples}，缓冲区 {buffer_size} 字节）: {source}"
    )]
    ProcessOutput {
        /// 失败前已成功送进编码器的帧数。
        frames_submitted: u64,
        /// 失败前已产出的码流段数。
        packets_emitted: u64,
        /// 编码器是否声明自己分配输出样本。
        provides_samples: bool,
        /// 编码器声明的输出缓冲区大小，单位字节。
        buffer_size: u32,
        /// 底层 Media Foundation HRESULT。
        #[source]
        source: windows::core::Error,
    },

    /// 读取异步编码器事件失败。
    #[error("读取编码器事件失败: {0}")]
    GetEvent(#[source] windows::core::Error),

    /// 编码器事件本身报告了错误。
    #[error("编码器事件报告错误: HRESULT 0x{0:08X}")]
    EncoderEvent(i32),

    /// 编码器没有提供 NV12 输入类型。
    #[error("编码器不支持 NV12 输入")]
    Nv12InputUnsupported,

    /// 编码器没有提供 H.264 输出类型。
    #[error("编码器不支持 H.264 输出")]
    H264OutputUnsupported,
}

impl MfEncoderError {
    /// 是否由 GPU 设备丢失/驱动重置引起。
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Windows(error) | Self::SubmitInput(error) | Self::GetEvent(error) => {
                super::dxgi_capture::is_device_lost_error(error)
            }
            Self::ProcessOutput { source, .. } => super::dxgi_capture::is_device_lost_error(source),
            Self::EncoderEvent(code) => {
                super::dxgi_capture::is_device_lost_code(windows::core::HRESULT(*code))
            }
            _ => false,
        }
    }
}

/// Media Foundation 运行时的 RAII 守卫。
///
/// `MFStartup` / `MFShutdown` 是引用计数式的；本结构保证异常路径也会配对关闭。
/// 字段顺序要求：它必须放在 `MfH264Encoder` 的最后一个字段，
/// 这样 COM 对象先释放，最后才关闭 MF 运行时。
pub(crate) struct MfSession;

impl MfSession {
    /// 启动 Media Foundation。
    pub(crate) fn start() -> Result<Self, MfEncoderError> {
        // SAFETY: MFStartup 只初始化进程级运行时，不访问我们的内存。
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self)
    }
}

impl Drop for MfSession {
    fn drop(&mut self) {
        // SAFETY: 与 start() 成对调用；即使返回错误也不会破坏内存。
        if let Err(error) = unsafe { MFShutdown() } {
            tracing::warn!(%error, "MFShutdown 失败，Media Foundation 运行时可能未完全释放");
        }
    }
}

/// 单个候选编码器配置成功后的产物。
struct ConfiguredEncoder {
    /// 已激活并配置好的 MFT。
    mft: IMFTransform,
    /// 可选的高级编码参数接口；部分驱动不实现。
    codec_api: Option<ICodecAPI>,
    /// 异步事件源，用于等待「需要输入 / 有输出」。
    events: IMFMediaEventGenerator,
    /// 编码器是否自己分配输出样本。
    output_provides_samples: bool,
    /// 编码器要求的输出缓冲区大小（字节），仅在不自带样本时使用。
    output_buffer_size: u32,
    /// 输出类型里携带的 SPS/PPS，用于补齐关键帧。
    sequence_header: Vec<u8>,
    /// 驱动上报的友好名称，日志与排障用。
    encoder_name: String,
    /// 实际落地的 Profile（High 或 Main）。
    profile: u32,
}

/// 硬件 H.264 编码器。
///
/// 使用顺序（上层必须遵守，否则会丢帧或永久等待）：
/// 1. `needs_input()` 为真时调用 `try_submit()` 送一帧；
/// 2. 每轮循环调用 `poll()` 取走已编码的码流；
/// 3. 丢帧或新客户端接入时调用 `request_keyframe()`。
pub struct MfH264Encoder {
    /// Media Foundation 变换对象。
    mft: IMFTransform,
    /// 高级编码参数接口。
    codec_api: Option<ICodecAPI>,
    /// 异步事件源。
    events: IMFMediaEventGenerator,
    /// 设备管理器；MFT 通过它直接访问 D3D11 设备，必须保活。
    /// 本字段只用于生命周期保活，代码里不会主动读取。
    #[allow(dead_code)]
    device_manager: IMFDXGIDeviceManager,
    /// 启动参数。
    config: MfEncoderConfig,
    /// 每帧时长，单位 100 纳秒。
    frame_duration_100ns: i64,
    /// 编码器是否自带输出样本。
    output_provides_samples: bool,
    /// 输出缓冲区大小（字节）。
    output_buffer_size: u32,
    /// 输出类型携带的 SPS/PPS。
    sequence_header: Vec<u8>,
    /// 编码器当前是否接受新输入。
    needs_input: bool,
    /// 下一次送帧时是否强制关键帧。
    keyframe_requested: bool,
    /// 已成功提交的帧数，统计与排障用。
    frames_submitted: u64,
    /// 已产出的码流段数，统计与排障用。
    packets_emitted: u64,
    /// 编码器给出 `HaveOutput` 事件、但样本里没有可用码流的次数。
    ///
    /// 驱动内部丢帧（例如重复画面被 VCE 跳过）会走这条路径；
    /// 单独计数才能区分「码流还没出来」和「编码器主动不输出」。
    empty_outputs: u64,
    /// 驱动给出有字节、但缺少 Annex-B 起始码的垃圾输出次数。
    ///
    /// 历史实测：AMD 驱动预热阶段会吐出整段 0xFF 的未初始化样本。
    /// 这类输出不是「编码器主动跳过」，必须单独计数，否则会被误算成
    /// 正常跳帧，掩盖编码器没热起来的事实。
    garbage_outputs: u64,
    /// 连续垃圾输出次数；任何有效码流或空输出都会清零。
    ///
    /// 用于识别运行中途驱动开始持续吐脏样本，不能只看首帧阶段的累计值。
    consecutive_garbage_outputs: u64,
    /// 驱动友好名称。
    encoder_name: String,
    /// 实际 Profile。
    profile: u32,
    /// GPU→CPU 回读器；为 `None` 时走显存直读（未经验证的旧路径）。
    ///
    /// 本机 AMD 实测：硬件 MFT 直读 D3D11 纹理会吐全 0xFF 的无效样本，
    /// 生产路径统一走「回读 + 内存样本」，同时保留无回读变体给探针对照。
    readback: Option<Nv12Readback>,
    /// 硬件路径复用的 CPU 输入缓冲池；与 `readback` 同时存在或同时缺失。
    ///
    /// 异步 MFT 收到 `METransformNeedInput` 只代表「输入队列有空位」，
    /// 不代表上一帧已经被完全消费。单块缓冲原地覆写时，编码器可能读到
    /// 被下一帧改过的数据，因此这里保留可配置的轮转池。
    input_buffers: Vec<IMFMediaBuffer>,
    /// 输入缓冲池的轮转下标，指向本帧要写入的那一块。
    input_buffer_cursor: usize,
    /// 输入缓冲池容量；0 表示每帧新建一块（最干净但最慢的对照档）。
    input_buffer_pool: usize,
    /// 累计 GPU→CPU 回读耗时（CopyResource + Map + 行拷贝 + Unmap）。
    copy_back_elapsed: Duration,
    /// 已完成回读的帧数，用于把累计耗时换算成单帧平均值。
    copy_back_frames: u64,
    /// CPU 回读流水线里已排入 STAGING 纹理、等待下一拍 Map/提交的帧时间戳。
    ///
    /// 只有 CPU 输入硬件路径使用：上一拍发起 GPU→staging 拷贝后先返回，
    /// 下一拍再 Map（此时拷贝已完成）并送进编码器，隐藏约 2 ms 的同步等待。
    pending_readback_timestamp: Option<i64>,
    /// MF 运行时守卫；必须保持在最后一个字段，保证先释放 COM 对象再 MFShutdown。
    /// 本字段只用于 Drop 时配对关闭运行时，代码里不会主动读取。
    #[allow(dead_code)]
    session: MfSession,
}

impl MfH264Encoder {
    /// 创建硬件 H.264 编码器。
    ///
    /// 会枚举系统里所有硬件 H.264 编码器，逐个尝试配置；
    /// 第一个成功的即被采用，全部失败则返回最后一次错误原因。
    pub fn new(device: &ID3D11Device, config: MfEncoderConfig) -> Result<Self, MfEncoderError> {
        Self::build(device, config, None)
    }

    /// 创建「硬件编码 + CPU 内存输入」的编码器。
    ///
    /// 硬件 MFT 依然负责 H.264 编码（GPU 加速），但输入先经 STAGING 纹理回读
    /// 到 CPU 内存样本。用于 `SPECTER_SCREEN_CPU_INPUT=1` 对照或运行期看门狗
    /// 判定零拷贝异常后的自动降级路径。
    pub fn new_cpu_input(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
    ) -> Result<Self, MfEncoderError> {
        let readback = Nv12Readback::new(device, context, config.width, config.height)?;
        // 输入缓冲数量由 `SPECTER_INPUT_BUFFER_POOL` 决定：
        // - N>=1：建 N 块缓冲轮转复用，避免异步编码器还没消费完上一帧
        //   就被本帧覆写；
        // - 0：每帧新建一块，用来对照「缓冲复用是否导致编码器读到脏数据」。
        let pool_size = input_buffer_pool_size();
        let mut input_buffers = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            // SAFETY: 只创建一块与回读输出等长的空内存缓冲，无外部指针。
            input_buffers.push(unsafe { MFCreateMemoryBuffer(readback.buffer_size())? });
        }
        Self::build(device, config, Some((readback, input_buffers, pool_size)))
    }

    /// 两种构造入口共用的初始化流程。
    fn build(
        device: &ID3D11Device,
        config: MfEncoderConfig,
        cpu_input: Option<(Nv12Readback, Vec<IMFMediaBuffer>, usize)>,
    ) -> Result<Self, MfEncoderError> {
        config.validate()?;
        let session = MfSession::start()?;
        let (readback, input_buffers, input_buffer_pool) = match cpu_input {
            Some((readback, buffers, pool_size)) => (Some(readback), buffers, pool_size),
            None => (None, Vec::new(), 0),
        };

        // 设备管理器让 MFT 直接拿到 D3D11 设备，从而能读 NV12 纹理。
        let mut reset_token = 0u32;
        let mut manager_slot: Option<IMFDXGIDeviceManager> = None;
        // SAFETY: 两个输出参数都是本栈上的有效指针。
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager_slot)? };
        let device_manager = manager_slot.ok_or_else(|| MfEncoderError::NoUsableEncoder {
            last_error: "MFCreateDXGIDeviceManager 没有返回设备管理器".to_string(),
        })?;
        // SAFETY: device 由调用方保证在编码器生命周期内有效；
        // 设备管理器内部会持有它的引用。
        unsafe { device_manager.ResetDevice(device, reset_token)? };

        let candidates = enumerate_encoders(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER)?;
        if candidates.is_empty() {
            return Err(MfEncoderError::NoUsableEncoder {
                last_error: "MFTEnumEx 没有枚举到硬件 H.264 编码器".to_string(),
            });
        }

        let mut last_error = String::from("没有尝试任何候选编码器");
        // 逐个候选尝试：不同厂商驱动对媒体类型和 ICodecAPI 的接受程度不同。
        for activate in &candidates {
            let candidate_name = activate_name(activate);
            match configure_candidate(activate, &device_manager, config) {
                Ok(configured) => {
                    tracing::info!(
                        encoder = %configured.encoder_name,
                        width = config.width,
                        height = config.height,
                        fps = config.fps,
                        bitrate_bps = config.bitrate_bps,
                        profile = configured.profile,
                        sequence_header_bytes = configured.sequence_header.len(),
                        input_buffer_pool,
                        zero_copy = readback.is_none(),
                        "硬件 H.264 编码器就绪（异步 MFT）"
                    );
                    return Ok(Self {
                        mft: configured.mft,
                        codec_api: configured.codec_api,
                        events: configured.events,
                        device_manager,
                        config,
                        frame_duration_100ns: config.frame_duration_100ns(),
                        output_provides_samples: configured.output_provides_samples,
                        output_buffer_size: configured.output_buffer_size,
                        sequence_header: configured.sequence_header,
                        needs_input: false,
                        keyframe_requested: true,
                        frames_submitted: 0,
                        packets_emitted: 0,
                        empty_outputs: 0,
                        garbage_outputs: 0,
                        consecutive_garbage_outputs: 0,
                        encoder_name: configured.encoder_name,
                        profile: configured.profile,
                        readback,
                        input_buffers,
                        input_buffer_cursor: 0,
                        input_buffer_pool,
                        copy_back_elapsed: Duration::ZERO,
                        copy_back_frames: 0,
                        pending_readback_timestamp: None,
                        session,
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        encoder = %candidate_name,
                        %error,
                        "候选编码器配置失败，继续尝试下一个"
                    );
                    last_error = format!("{candidate_name}: {error}");
                }
            }
        }

        Err(MfEncoderError::NoUsableEncoder { last_error })
    }

    /// 编码器是否准备好接收下一帧。
    pub fn needs_input(&self) -> bool {
        self.needs_input
    }

    /// 丢弃回读流水线里尚未提交的待处理帧（编码器复用/会话恢复时调用）。
    pub fn clear_pending_readback(&mut self) {
        self.pending_readback_timestamp = None;
    }

    /// 请求下一个提交的帧编码成关键帧。
    ///
    /// 只有在确实丢过帧、或新客户端需要立即出图时才调用；
    /// 每请求一次只影响一帧，之后自动恢复正常帧。
    pub fn request_keyframe(&mut self) {
        self.keyframe_requested = true;
    }

    /// 编码器上报的名称。
    pub fn encoder_name(&self) -> &str {
        &self.encoder_name
    }

    /// 是否采用 D3D11 显存零拷贝直通输入（无 GPU→CPU 回读）。
    pub fn is_zero_copy(&self) -> bool {
        self.readback.is_none()
    }

    /// 实际使用的 H.264 Profile 数值。
    pub fn profile(&self) -> u32 {
        self.profile
    }

    /// 累计 GPU→CPU 回读耗时。
    pub fn copy_back_elapsed(&self) -> Duration {
        self.copy_back_elapsed
    }

    /// 已完成回读的帧数。
    pub fn copy_back_frames(&self) -> u64 {
        self.copy_back_frames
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

    /// 连续垃圾输出次数；有效码流或空输出会清零。
    pub fn consecutive_garbage_outputs(&self) -> u64 {
        self.consecutive_garbage_outputs
    }

    /// 输出类型携带的 SPS/PPS 字节数；为 0 表示驱动没有给出。
    pub fn sequence_header_len(&self) -> usize {
        self.sequence_header.len()
    }

    /// 当前 CPU 输入缓冲池容量；0 表示每帧新建。
    pub fn input_buffer_pool(&self) -> usize {
        self.input_buffer_pool
    }

    /// 运行中热更新码率目标。
    ///
    /// 通过 `ICodecAPI` 直接改写 MeanBitRate/MaxBitRate/BufferSize，并回读确认；
    /// 驱动不支持动态修改时返回 `false`，由上层重建编码器兜底。
    pub fn update_bitrate(&mut self, bitrate_bps: u32) -> bool {
        if bitrate_bps == 0 {
            return false;
        }
        let Some(api) = self.codec_api.as_ref() else {
            return false;
        };
        let buffer_bits = bitrate_bps.saturating_mul(RATE_CONTROL_BUFFER_MS) / MILLIS_PER_SECOND;
        let updates = [
            (&CODECAPI_AVEncCommonMeanBitRate, bitrate_bps, "平均码率"),
            (&CODECAPI_AVEncCommonMaxBitRate, bitrate_bps, "最大码率"),
            (&CODECAPI_AVEncCommonBufferSize, buffer_bits, "码控缓冲"),
        ];
        for (key, value, label) in updates {
            let variant = variant_u32(value);
            // SAFETY: key 是静态 GUID，variant 在调用期间有效。
            if let Err(error) = unsafe { api.SetValue(key, &variant) } {
                tracing::debug!(%error, option = label, value, "运行中热更新码率失败");
                return false;
            }
        }
        // 回读确认驱动真的采用新值，而不是只返回 S_OK。
        match read_codec_u32(api, &CODECAPI_AVEncCommonMeanBitRate) {
            Ok(actual) if actual == bitrate_bps => {
                self.config.bitrate_bps = bitrate_bps;
                true
            }
            Ok(actual) => {
                tracing::debug!(expected = bitrate_bps, actual, "码率热更新回读不一致");
                false
            }
            Err(error) => {
                tracing::debug!(%error, "码率热更新回读失败");
                false
            }
        }
    }

    /// 取一块本帧可写的 CPU 输入缓冲。
    ///
    /// 池容量为 0 时每帧新建；否则按下标轮转，保证本帧写入的缓冲
    /// 不是上一帧刚送进异步编码器的那一块。
    fn next_input_buffer(&mut self) -> Result<IMFMediaBuffer, MfEncoderError> {
        if self.input_buffer_pool == 0 {
            let readback = self
                .readback
                .as_ref()
                .ok_or_else(|| MfEncoderError::InvalidConfig("硬件回读器缺失，编码器状态不一致"))?;
            // SAFETY: 只创建一块与回读输出等长的空内存缓冲，无外部指针。
            return unsafe { Ok(MFCreateMemoryBuffer(readback.buffer_size())?) };
        }
        let pool_len = self.input_buffers.len();
        if pool_len == 0 {
            return Err(MfEncoderError::InvalidConfig("硬件 CPU 输入缓冲池为空，编码器状态不一致"));
        }
        let index = self.input_buffer_cursor % pool_len;
        let buffer = self.input_buffers[index].clone();
        self.input_buffer_cursor = (index + 1) % pool_len;
        Ok(buffer)
    }

    /// 把一张 NV12 纹理数组的指定层送进编码器。
    ///
    /// `subresource_index` 是纹理数组层号（MipLevels=1，即 D3D11 子资源下标）；
    /// 零拷贝路径把它传给 `MFCreateDXGISurfaceBuffer`，CPU 回读路径据此挑层。
    ///
    /// 返回 `Ok(true)` 表示已接收；`Ok(false)` 表示编码器暂时不收
    /// （还没收到 `METransformNeedInput`，或刚返回 `MF_E_NOTACCEPTING`），
    /// 调用方应保留这一帧稍后重试，而不是丢弃。
    pub fn try_submit(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        if !self.needs_input {
            return Ok(false);
        }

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

        // CPU 回读路径（显式开关或运行期降级时使用）：一帧流水线。
        // 上一拍只发起 GPU→staging 拷贝；本拍趁拷贝早已完成再 Map 到内存并
        // 送进编码器，同时把当前帧的拷贝排给下一拍，隐藏约 2 ms 的 Map 同步等待。
        if self.readback.is_some() {
            let Some(pending_timestamp) = self.pending_readback_timestamp.take() else {
                // 流水线首帧：先排拷贝并视为已接收，下一拍再真正送入编码器。
                // 返回 true 是为了让上层正常打开静帧复送窗口，避免静止桌面死锁。
                let readback = self.readback.as_ref().ok_or_else(|| {
                    MfEncoderError::InvalidConfig("硬件回读器缺失，编码器状态不一致")
                })?;
                readback.begin_copy(texture, subresource_index)?;
                self.pending_readback_timestamp = Some(timestamp_100ns);
                return Ok(true);
            };
            let buffer = self.next_input_buffer()?;
            let copy_start = Instant::now();
            {
                let readback = self.readback.as_ref().ok_or_else(|| {
                    MfEncoderError::InvalidConfig("硬件回读器缺失，编码器状态不一致")
                })?;
                readback.finish_copy_into(&buffer)?;
            }
            self.copy_back_elapsed += copy_start.elapsed();
            self.copy_back_frames = self.copy_back_frames.saturating_add(1);
            let accepted = self.try_submit_buffer(&buffer, pending_timestamp)?;
            // 无论上一帧是否被编码器暂时拒收，都把当前帧排进流水线供下一拍提交。
            let readback = self
                .readback
                .as_ref()
                .ok_or_else(|| MfEncoderError::InvalidConfig("硬件回读器缺失，编码器状态不一致"))?;
            readback.begin_copy(texture, subresource_index)?;
            self.pending_readback_timestamp = Some(timestamp_100ns);
            return Ok(accepted);
        }

        // SAFETY: 以下调用都使用编码器自己返回/要求的对象和流编号；
        // DXGI 表面缓冲区只是包装纹理数组的一个层，不复制像素。
        unsafe {
            let sample = MFCreateSample()?;
            let buffer = MFCreateDXGISurfaceBuffer(
                &ID3D11Texture2D::IID,
                texture,
                subresource_index,
                false,
            )?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(timestamp_100ns)?;
            sample.SetSampleDuration(self.frame_duration_100ns)?;

            if self.keyframe_requested {
                if let Some(api) = &self.codec_api {
                    let value = variant_u32(1);
                    // 个别驱动不支持强制关键帧；失败不阻断正常编码。
                    if let Err(error) = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &value) {
                        tracing::debug!(%error, "强制关键帧请求被驱动忽略");
                    }
                }
                self.keyframe_requested = false;
            }

            match self.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {
                    self.needs_input = false;
                    self.frames_submitted += 1;
                    Ok(true)
                }
                Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(error) => Err(MfEncoderError::SubmitInput(error)),
            }
        }
    }

    /// 用调用方准备好的 CPU 内存缓冲区送一帧（硬件编码兼容路径）。
    ///
    /// 本机实测（AMD Radeon RX 580 + AMDh264Encoder）：把 D3D11 纹理直接包成
    /// `MFCreateDXGISurfaceBuffer` 送进去时，编码器只吐出第一帧码流，之后每个
    /// `METransformHaveOutput` 事件取回的样本长度都是 0。改成先回读到 CPU、
    /// 再用普通 `IMFMediaBuffer` 送帧后恢复正常。因此硬件路径保留这条兜底入口，
    /// 由上层根据驱动兼容性选择，而不是写死在编码器里。
    pub fn try_submit_buffer(
        &mut self,
        buffer: &IMFMediaBuffer,
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        if !self.needs_input {
            return Ok(false);
        }

        // 诊断：先确认送进编码器的内存样本本身是否已经是脏数据，
        // 再决定问题出在回读路径还是编码器。
        if probe_input_bytes_enabled() {
            probe_input_buffer(buffer, self.frames_submitted);
        }

        // SAFETY: buffer 由调用方持有并在本次调用期间有效；样本只增加引用计数。
        unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(buffer)?;
            sample.SetSampleTime(timestamp_100ns)?;
            sample.SetSampleDuration(self.frame_duration_100ns)?;

            if self.keyframe_requested {
                if let Some(api) = &self.codec_api {
                    let value = variant_u32(1);
                    // 个别驱动不支持强制关键帧；失败不阻断正常编码。
                    if let Err(error) = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &value) {
                        tracing::debug!(%error, "强制关键帧请求被驱动忽略");
                    }
                }
                self.keyframe_requested = false;
            }

            match self.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {
                    self.needs_input = false;
                    self.frames_submitted += 1;
                    Ok(true)
                }
                Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(error) => Err(MfEncoderError::SubmitInput(error)),
            }
        }
    }

    /// 取走已经编码完成的码流。
    ///
    /// `wait` 为 `Duration::ZERO` 时只做一次非阻塞检查；
    /// 否则在时限内以 1 毫秒间隔轮询，适合 30 帧的实时循环。
    pub fn poll(&mut self, wait: Duration) -> Result<Vec<EncodedPacket>, MfEncoderError> {
        let deadline = Instant::now() + wait;
        let mut packets = Vec::new();

        loop {
            self.drain_events(&mut packets)?;

            // 非阻塞模式只跑一轮；有等待时限时继续轮询到 deadline。
            if wait.is_zero() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(EVENT_POLL_INTERVAL);
        }

        Ok(packets)
    }

    /// 排空当前所有待处理事件，把输出码流收集到 `packets`。
    fn drain_events(&mut self, packets: &mut Vec<EncodedPacket>) -> Result<(), MfEncoderError> {
        loop {
            // SAFETY: 事件生成器由编码器实现，调用约定由 MF 保证。
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => event,
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(error) => return Err(MfEncoderError::GetEvent(error)),
            };

            // 事件本身可能携带失败状态；先检查再处理类型。
            if let Err(error) = unsafe { event.GetStatus() } {
                return Err(MfEncoderError::EncoderEvent(error.code().0));
            }

            let event_type = unsafe { event.GetType() }.map_err(MfEncoderError::GetEvent)?;

            tracing::trace!(event_type = format_args!("0x{:08X}", event_type), "收到编码器事件");
            if event_type == METransformNeedInput.0 as u32 {
                self.needs_input = true;
            } else if event_type == METransformHaveOutput.0 as u32 {
                self.drain_output(packets)?;
            }
            // 其余事件（流开始、排空完成等）当前阶段不需要处理。
        }
    }

    /// 处理一个 `METransformHaveOutput` 事件。
    ///
    /// 关键约束（AMD 驱动实测）：每个 `METransformHaveOutput` 事件只能调用一次
    /// `ProcessOutput`。AMDh264Encoder 在第二次调用时直接返回 `0x8000FFFF`
    /// （灾难性故障）；FFmpeg 的 `mf_receive_sample` 与 Spike H 也都是
    /// 「一个事件取一个样本」。因此这里不做循环排空，后续输出继续靠事件驱动。
    fn drain_output(&mut self, packets: &mut Vec<EncodedPacket>) -> Result<(), MfEncoderError> {
        // 编码器自带样本时传空；否则调用方必须准备样本和缓冲区。
        let sample_slot: ManuallyDrop<Option<IMFSample>> = if self.output_provides_samples {
            ManuallyDrop::new(None)
        } else {
            // SAFETY: 缓冲区大小取自编码器的 GetOutputStreamInfo。
            let sample = unsafe {
                let sample = MFCreateSample()?;
                let buffer = MFCreateMemoryBuffer(self.output_buffer_size)?;
                sample.AddBuffer(&buffer)?;
                sample
            };
            ManuallyDrop::new(Some(sample))
        };

        let mut output = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: sample_slot,
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        // SAFETY: output 是长度 1、字段完整的有效数组。
        let result = unsafe { self.mft.ProcessOutput(0, &mut output, &mut status) };

        // 无论成功还是失败，都要把 ManuallyDrop 里的引用取出来手动释放，
        // 否则 MFT 返回的样本会泄漏。
        let produced = unsafe { ManuallyDrop::take(&mut output[0].pSample) };
        // 诊断用：dwStatus 的非零位表示驱动「交回了一个不完整/异常的输出」，
        // 这是判断垃圾样本来源的关键证据，排查结束后可降回 trace。
        let output_status = output[0].dwStatus;
        if output_status != 0 {
            tracing::debug!(
                frames_submitted = self.frames_submitted,
                output_status,
                succeeded = result.is_ok(),
                "ProcessOutput 返回了非零 dwStatus"
            );
        }
        unsafe { ManuallyDrop::drop(&mut output[0].pEvents) };

        match result {
            Ok(()) => {
                if let Some(sample) = produced {
                    match self.packet_from_sample(&sample)? {
                        PacketOutcome::Packet(packet) => packets.push(packet),
                        // 空样本与垃圾样本都已在编码器内部计数，这里不再处理。
                        PacketOutcome::Empty | PacketOutcome::Garbage => {}
                    }
                }
            }
            // 这是正常的「暂时没有输出」，不是错误。
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                tracing::debug!(
                    frames_submitted = self.frames_submitted,
                    "HaveOutput 事件但 ProcessOutput 仍缺输入"
                );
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
        Ok(())
    }

    fn packet_from_sample(&mut self, sample: &IMFSample) -> Result<PacketOutcome, MfEncoderError> {
        // 仅测试构建使用的故障注入：零拷贝运行到中段后模拟驱动连续吐 5 帧垃圾样本，
        // 验证中途脏包降级与随后自动重试恢复零拷贝的完整状态机。
        #[cfg(test)]
        if self.readback.is_none()
            && std::env::var_os("SPECTER_TEST_INJECT_MIDSTREAM_GARBAGE").is_some()
        {
            /// 注入前至少先产出一些有效帧，确保走的是“运行中途”而不是首帧阶段。
            const INJECT_AFTER_FRAMES: u64 = 30;
            /// 连续垃圾帧数需达到降级阈值 5。
            const INJECT_GARBAGE_FRAMES: u64 = 5;
            static REMAINING: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(INJECT_GARBAGE_FRAMES);
            let remaining = REMAINING.load(std::sync::atomic::Ordering::Relaxed);
            if self.frames_submitted >= INJECT_AFTER_FRAMES && remaining > 0 {
                REMAINING.store(remaining - 1, std::sync::atomic::Ordering::Relaxed);
                self.garbage_outputs = self.garbage_outputs.saturating_add(1);
                self.consecutive_garbage_outputs =
                    self.consecutive_garbage_outputs.saturating_add(1);
                return Ok(PacketOutcome::Garbage);
            }
        }
        let outcome = packet_from_sample(sample, &self.sequence_header, self.frame_duration_100ns)?;
        match &outcome {
            PacketOutcome::Packet(_) => {
                self.packets_emitted += 1;
                self.consecutive_garbage_outputs = 0;
            }
            // 重复画面被驱动跳过：不是错误，也不产生码流。
            PacketOutcome::Empty => {
                self.empty_outputs += 1;
                self.consecutive_garbage_outputs = 0;
            }
            // 驱动预热期或异常时的未初始化样本：上层必须丢弃，不能污染参考帧链。
            PacketOutcome::Garbage => {
                self.garbage_outputs += 1;
                self.consecutive_garbage_outputs =
                    self.consecutive_garbage_outputs.saturating_add(1);
            }
        }
        Ok(outcome)
    }
}

/// 原始输出样本的缓冲形态（TEMP 诊断，随垃圾样本排查结束删除）。
#[derive(Debug)]
struct RawSampleInfo {
    /// 样本里挂载的缓冲个数；0 表示驱动交回的是空样本。
    buffer_count: u32,
    /// 是否有任一缓冲可转换成 IMFDXGIBuffer，即结果寄居在 GPU 表面积。
    dxgi_backed: bool,
    /// 所有缓冲声明容量的总和，单位字节。
    max_len: usize,
    /// 所有缓冲当前已写入长度的总和，单位字节。
    current_len: usize,
    /// 第一个可加锁缓冲的前导 0xFF 个数，用于判断是否整块未初始化。
    leading_ff: usize,
    /// 第一个可加锁缓冲的前 16 字节，用于肉眼比对 NAL 起始码。
    head: [u8; RAW_HEAD_BYTES],
}

impl Default for RawSampleInfo {
    fn default() -> Self {
        Self {
            buffer_count: 0,
            dxgi_backed: false,
            max_len: 0,
            current_len: 0,
            leading_ff: 0,
            head: [0u8; RAW_HEAD_BYTES],
        }
    }
}

/// 直接读编码器交回的原始样本，不经过 `ConvertToContiguousBuffer`。
///
/// 存在的意义只有一个：把「驱动写坏」和「连续化读空」分开。任何失败都不
/// 上抛，诊断失败本身不能影响码流判定。
fn inspect_raw_sample(sample: &IMFSample) -> RawSampleInfo {
    let mut info = RawSampleInfo::default();
    // SAFETY: GetBufferCount 只读取样本自身的计数，不涉及外部内存。
    let Ok(count) = (unsafe { sample.GetBufferCount() }) else {
        return info;
    };
    info.buffer_count = count;
    for index in 0..count {
        // SAFETY: index 一定小于样本自报的缓冲数，索引合法。
        let Ok(raw) = (unsafe { sample.GetBufferByIndex(index) }) else {
            continue;
        };
        if raw.cast::<IMFDXGIBuffer>().is_ok() {
            info.dxgi_backed = true;
        }
        // SAFETY: 两个长度查询只读缓冲自身的元数据。
        if let Ok(len) = unsafe { raw.GetMaxLength() } {
            info.max_len += len as usize;
        }
        if let Ok(len) = unsafe { raw.GetCurrentLength() } {
            info.current_len += len as usize;
        }
        // DXGI 表面无法 Lock，只有普通内存缓冲能采到内容。
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut lock_max = 0u32;
        let mut lock_current = 0u32;
        // SAFETY: 三个输出指针都指向本栈变量；成功后必须在同一缓冲上 Unlock。
        if unsafe { raw.Lock(&mut ptr, Some(&mut lock_max), Some(&mut lock_current)) }.is_ok() {
            if !ptr.is_null() && lock_current > 0 {
                // SAFETY: Lock 保证 [ptr, ptr + lock_current) 在 Unlock 前可读。
                let bytes = unsafe { std::slice::from_raw_parts(ptr, lock_current as usize) };
                info.leading_ff = bytes.iter().take_while(|byte| **byte == 0xFF).count();
                let head_len = bytes.len().min(RAW_HEAD_BYTES);
                info.head[..head_len].copy_from_slice(&bytes[..head_len]);
            }
            // SAFETY: 与上面的 Lock 成对。
            let _ = unsafe { raw.Unlock() };
        }
    }
    info
}

/// 把编码器输出的 `IMFSample` 转成一段可发送的 Annex-B 码流。
///
/// 硬件与软件编码器共用：两者取样本内容的方式一致，差别只在样本由谁分配。
/// `sequence_header` 来自输出媒体类型，用于在关键帧缺少 SPS/PPS 时补齐
/// （部分驱动把参数集放在媒体类型里，不随每个 IDR 重复发送）。
pub(crate) fn packet_from_sample(
    sample: &IMFSample,
    sequence_header: &[u8],
    fallback_duration_100ns: i64,
) -> Result<PacketOutcome, MfEncoderError> {
    // SAFETY: sample 来自编码器输出；缓冲区在 Unlock 前保持有效。
    let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
    let mut data_ptr: *mut u8 = std::ptr::null_mut();
    let mut max_len = 0u32;
    let mut current_len = 0u32;
    // SAFETY: 三个输出指针都指向本栈变量，buffer 在 Unlock 前保持有效。
    unsafe {
        buffer.Lock(&mut data_ptr, Some(&mut max_len), Some(&mut current_len))?;
    }
    if data_ptr.is_null() || current_len == 0 {
        // 空样本没有内容，但仍需解锁。
        unsafe { buffer.Unlock()? };
        return Ok(PacketOutcome::Empty);
    }
    // SAFETY: MF 保证 [data_ptr, data_ptr + current_len) 在 Unlock 前可读。
    let data = unsafe { std::slice::from_raw_parts(data_ptr, current_len as usize) }.to_vec();
    unsafe { buffer.Unlock()? };

    // SAFETY: 这三个属性读取都只接受 MF 样本自身的值；缺失时用默认值兜底。
    let timestamp_100ns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
    let duration_100ns = unsafe { sample.GetSampleDuration() }.unwrap_or(fallback_duration_100ns);
    let clean_point = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }
        .map(|value| value != 0)
        .unwrap_or(false);
    let has_idr = contains_nal(&data, NAL_TYPE_IDR);
    let keyframe = clean_point || has_idr;

    // 关键帧必须能独立解码：有些驱动把 SPS/PPS 放在输出类型的
    // MF_MT_MPEG_SEQUENCE_HEADER 里，不随每个 IDR 重复发送。
    // 这里只补缺失的那一类参数集，避免重复发送已有内容。
    let mut data = data;
    if keyframe && !sequence_header.is_empty() {
        let (header_sps, header_pps) = extract_parameter_sets(sequence_header);
        let missing_sps = !contains_nal(&data, NAL_TYPE_SPS);
        let missing_pps = !contains_nal(&data, NAL_TYPE_PPS);
        let mut prefix = Vec::new();
        if missing_sps && let Some(sps) = header_sps {
            prefix.extend_from_slice(&sps);
        }
        if missing_pps && let Some(pps) = header_pps {
            prefix.extend_from_slice(&pps);
        }
        if !prefix.is_empty() {
            prefix.extend_from_slice(&data);
            data = prefix;
        }
    }

    // 编码器预热阶段偶尔会吐出未初始化的垃圾样本（历史实测：整段除首字节
    // 外全是 0xFF）。没有 Annex-B 起始码的数据任何解码器都无法使用，
    // 直接丢弃，避免污染接收端的参考帧链。
    if !has_annex_b_start_code(&data) {
        // TEMP 诊断：量化垃圾样本的形态（前导 FF 长度、尾部字节、起始码位置）。
        let leading_ff = data.iter().take_while(|byte| **byte == 0xFF).count();
        let trailing_ff = data.iter().rev().take_while(|byte| **byte == 0xFF).count();
        let first_sc = (0..data.len().saturating_sub(2))
            .find(|index| data[*index] == 0 && data[*index + 1] == 0 && data[*index + 2] == 1);
        let tail_start = data.len().saturating_sub(16);
        // 诊断：绕过 ConvertToContiguousBuffer，直接检查编码器交回的原始缓冲。
        // 原始缓冲本身是 0xFF 说明驱动没写内容；原始缓冲有数据而连续化结果是
        // 0xFF 说明结果寄居在 GPU 表面上，连续化没有把它下载下来。
        let raw = inspect_raw_sample(sample);
        if let Some(dir) = std::env::var_os("SPECTER_DUMP_GARBAGE_DIR") {
            static DUMP_SEQ: std::sync::atomic::AtomicUsize =
                std::sync::atomic::AtomicUsize::new(0);
            let seq = DUMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if seq < 4 {
                let path = std::path::PathBuf::from(dir).join(format!("garbage-{seq}.bin"));
                let _ = std::fs::write(&path, &data);
            }
        }
        tracing::debug!(
            bytes = data.len(),
            keyframe,
            leading_ff,
            trailing_ff,
            first_sc,
            contiguous_max_len = max_len,
            contiguous_len = current_len,
            raw_buffers = raw.buffer_count,
            raw_dxgi = raw.dxgi_backed,
            raw_max_len = raw.max_len,
            raw_len = raw.current_len,
            raw_leading_ff = raw.leading_ff,
            raw_head = format_args!("{:02X?}", raw.head),
            timestamp_100ns,
            head = format_args!("{:02X?}", &data[..data.len().min(24)]),
            tail = format_args!("{:02X?}", &data[tail_start..]),
            "编码输出缺少 Annex-B 起始码，丢弃该段"
        );
        return Ok(PacketOutcome::Garbage);
    }

    Ok(PacketOutcome::Packet(EncodedPacket { data, timestamp_100ns, duration_100ns, keyframe }))
}

/// 枚举系统中的硬件 H.264 编码器。
pub(crate) fn enumerate_encoders(flags: MFT_ENUM_FLAG) -> Result<Vec<IMFActivate>, MfEncoderError> {
    let register_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut raw_list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;

    // SAFETY: 输出指针都指向本栈变量；返回的数组由 CoTaskMemAlloc 分配。
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&register_info),
            &mut raw_list,
            &mut count,
        )?;
    }

    let mut encoders = Vec::with_capacity(count as usize);
    if !raw_list.is_null() && count > 0 {
        // SAFETY: 按文档，MFTEnumEx 成功时返回 count 个连续元素。
        let slice = unsafe { std::slice::from_raw_parts(raw_list, count as usize) };
        for item in slice {
            // 克隆 COM 引用，数组本身马上释放。
            if let Some(activate) = item.as_ref() {
                encoders.push(activate.clone());
            }
        }
        // SAFETY: 数组由 MF 用 CoTaskMemAlloc 分配，必须用 CoTaskMemFree 释放。
        unsafe { CoTaskMemFree(Some(raw_list as *const core::ffi::c_void)) };
    }

    Ok(encoders)
}

/// 读取激活对象的友好名称。
pub(crate) fn activate_name(activate: &IMFActivate) -> String {
    let mut buffer = [0u16; ENCODER_NAME_BUFFER_LEN];
    // SAFETY: 传入的是定长可写切片，长度由 windows crate 转成容量。
    match unsafe { activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, None) } {
        Ok(()) => String::from_utf16_lossy(&buffer).trim_end_matches('\0').to_string(),
        Err(_) => "未知硬件编码器".to_string(),
    }
}

/// 配置单个候选编码器。
///
/// 顺序是硬约束（Spike G/H 实测）：
/// 1. 异步 MFT 先解锁，再设低延迟；
/// 2. 先选输出类型；
/// 3. ICodecAPI 选项必须在 SetOutputType 之前；
/// 4. SetOutputType 之后才能注入 D3D 设备管理器；
/// 5. 最后设输入类型并启动流。
fn configure_candidate(
    activate: &IMFActivate,
    device_manager: &IMFDXGIDeviceManager,
    mut config: MfEncoderConfig,
) -> Result<ConfiguredEncoder, MfEncoderError> {
    let encoder_name = activate_name(activate);
    // 诊断开关 SPECTER_MF_BITRATE_BPS：覆盖码控目标码率，便于 A/B 验证码控是否生效。
    if let Some(bps) = std::env::var("SPECTER_MF_BITRATE_BPS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| *value > 0)
    {
        tracing::warn!(encoder = %encoder_name, bitrate_bps = bps, "诊断开关生效：覆盖码控目标码率");
        config.bitrate_bps = bps;
    }

    // SAFETY: activate 由 MFTEnumEx 返回且在本函数内保持存活。
    let mft: IMFTransform = unsafe { activate.ActivateObject()? };
    let attributes: IMFAttributes = unsafe { mft.GetAttributes()? };

    // SAFETY: 属性键是 MF 静态 GUID，GetUINT32 按 UINT32 返回值解释。
    let is_async = unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0);
    if is_async == 1 {
        // 未解锁的异步 MFT 会拒绝 SetOutputType / SetInputType。
        // SAFETY: attributes 属于当前候选编码器，调用期间保持存活。
        unsafe { attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)? };
    }
    // 诊断开关 SPECTER_MF_SKIP_LOWLATENCY=1：同时跳过属性层与 ICodecAPI 层的
    // 低延迟设置，用于排查 AMD 驱动「低延迟 + 显示远程」组合是否产生空输出样本。
    let skip_low_latency = std::env::var_os("SPECTER_MF_SKIP_LOWLATENCY").is_some();
    if skip_low_latency {
        tracing::warn!(encoder = %encoder_name, "诊断开关生效：跳过 MF_LOW_LATENCY 与低延迟模式");
    } else if let Err(error) = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) } {
        // 低延迟只是优化项，驱动不支持时照常工作。
        tracing::debug!(encoder = %encoder_name, %error, "编码器不支持 MF_LOW_LATENCY");
    }

    // ICodecAPI 是可选接口；没有它就只能用媒体类型里的默认参数。
    let codec_api: Option<ICodecAPI> = mft.cast().ok();
    if codec_api.is_none() {
        tracing::warn!(encoder = %encoder_name, "编码器未实现 ICodecAPI，码率与低延迟参数可能不生效");
    }

    // 先构造输出媒体类型，但暂不 SetOutputType。
    let output_type = select_output_type(&mft, &config)?;

    // 这些选项必须在 SetOutputType 之前写入。
    apply_codec_options(codec_api.as_ref(), &config, &encoder_name);
    // 写入后立刻回读：SetValue 返回 S_OK 不代表驱动真的采用该值，
    // 有些 MFT 会静默忽略不支持的属性。
    log_codec_readback(codec_api.as_ref(), &encoder_name, "类型协商前");
    if std::env::var_os("SPECTER_MF_DUMP_CODECAPI").is_some() {
        log_codec_api_support(codec_api.as_ref(), &encoder_name);
    }

    // 诊断开关 SPECTER_MF_PROFILE：直接钉死 Profile，跳过 High→Main 回退链。
    // 取值 100 = High，77 = Main；其他值按未设置处理。
    let forced_profile = std::env::var("SPECTER_MF_PROFILE")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| *value == H264_PROFILE_HIGH || *value == H264_PROFILE_MAIN);
    // 先试 High（压缩效率更好），失败回退 Main（兼容性最好）。
    // SAFETY: output_type 与 mft 都由本次配置持有，属性键为 MF 静态 GUID。
    let profile = if let Some(forced) = forced_profile {
        unsafe {
            output_type.SetUINT32(&MF_MT_MPEG2_PROFILE, forced)?;
            mft.SetOutputType(0, &output_type, 0)?;
        }
        tracing::warn!(encoder = %encoder_name, profile = forced, "诊断开关生效：强制 Profile");
        forced
    } else {
        let high_result = unsafe {
            output_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_HIGH)
                .and_then(|()| mft.SetOutputType(0, &output_type, 0))
        };
        match high_result {
            Ok(()) => H264_PROFILE_HIGH,
            Err(high_error) => {
                tracing::debug!(
                    encoder = %encoder_name,
                    %high_error,
                    "High Profile 不被接受，回退 Main Profile"
                );
                unsafe {
                    output_type.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_MAIN)?;
                    mft.SetOutputType(0, &output_type, 0)?;
                }
                H264_PROFILE_MAIN
            }
        }
    };

    // 设备管理器必须在输入类型之前注入；MFT 会持有它的引用。
    // 诊断开关 SPECTER_MF_SKIP_D3D_MANAGER=1：本机 AMD 驱动挂载管理器后约一半
    // 输出样本是未填充的 0xFF 块；输入本身走 CPU 内存，理论上不依赖设备管理器。
    if std::env::var_os("SPECTER_MF_SKIP_D3D_MANAGER").is_some() {
        tracing::warn!(encoder = %encoder_name, "诊断开关生效：跳过 MFT_MESSAGE_SET_D3D_MANAGER");
    } else {
        // SAFETY: device_manager 由调用方在编码器生命周期内保活。
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, device_manager.as_raw() as usize)?;
        }
    }

    let input_type = select_input_type(&mft, &config)?;
    // SAFETY: 流编号与媒体类型都来自编码器自身。
    unsafe { mft.SetInputType(0, &input_type, 0)? };

    // 再回读一次：只有协商后的值才代表真正进入编码循环的配置。
    log_codec_readback(codec_api.as_ref(), &encoder_name, "类型协商后");

    // 输出流信息决定我们要不要自己准备样本缓冲区。
    let stream_info = unsafe { mft.GetOutputStreamInfo(0)? };
    let driver_provides_samples =
        stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
    // 诊断开关 SPECTER_MF_FORCE_CLIENT_BUFFER=1：强制由我们自备输出缓冲，
    // 用于 A/B 验证驱动是否把未初始化的内部样本当成有效输出交回来。
    let force_client_buffer = std::env::var_os("SPECTER_MF_FORCE_CLIENT_BUFFER").is_some();
    let output_provides_samples = driver_provides_samples && !force_client_buffer;
    // 驱动自带样本时 cbSize 为 0；自备缓冲区必须给一个足够大的上限。
    // H.264 单帧不可能超过原始 NV12 帧大小，用它兜底。
    let fallback_buffer_size =
        ((config.width as u64) * (config.height as u64) * 3 / 2).min(u32::MAX as u64) as u32;
    let output_buffer_size =
        if stream_info.cbSize != 0 { stream_info.cbSize } else { fallback_buffer_size };

    tracing::debug!(
        encoder = %encoder_name,
        is_async,
        provides_samples = output_provides_samples,
        buffer_size = output_buffer_size,
        output_stream_flags = stream_info.dwFlags,
        "编码器类型协商完成"
    );
    // 有些驱动把 SPS/PPS 放在输出类型的属性里，提前取出来备用。
    let sequence_header = read_sequence_header(&output_type);

    // 注意：这里绝不能发 MFT_MESSAGE_COMMAND_FLUSH；Spike G 实测会导致
    // 预热阶段连续 0x8000FFFF。
    // SAFETY: 两条消息的 wParam 必须为 0，编码器此时已完成类型协商。
    unsafe {
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }

    // 硬件编码器按规范是异步 MFT，必须能拿到事件生成器。
    let events: IMFMediaEventGenerator = mft.cast()?;

    Ok(ConfiguredEncoder {
        mft,
        codec_api,
        events,
        output_provides_samples,
        output_buffer_size,
        sequence_header,
        encoder_name,
        profile,
    })
}

/// 从编码器的输出类型里选一个 H.264 类型，并写入目标参数。
fn select_output_type(
    mft: &IMFTransform,
    config: &MfEncoderConfig,
) -> Result<IMFMediaType, MfEncoderError> {
    for index in 0..MAX_MEDIA_TYPE_CANDIDATES {
        // 越界会返回错误，当作「枚举结束」处理。
        // SAFETY: 索引从 0 递增，失败的索引不会被继续使用。
        let Ok(media_type) = (unsafe { mft.GetOutputAvailableType(0, index) }) else {
            break;
        };
        let subtype = unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        if subtype != MFVideoFormat_H264 {
            continue;
        }

        // SAFETY: 属性键都是 MF 定义的静态 GUID，类型来自编码器自身。
        unsafe {
            media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(config.width, config.height))?;
            media_type.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(config.fps, 1))?;
            media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_pair(1, 1))?;
            media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            media_type.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)?;
        }
        return Ok(media_type);
    }

    Err(MfEncoderError::H264OutputUnsupported)
}

/// 从编码器的输入类型里选 NV12，并声明 BT.709 有限范围。
fn select_input_type(
    mft: &IMFTransform,
    config: &MfEncoderConfig,
) -> Result<IMFMediaType, MfEncoderError> {
    for index in 0..MAX_MEDIA_TYPE_CANDIDATES {
        // SAFETY: 同 select_output_type，越界即结束。
        let Ok(media_type) = (unsafe { mft.GetInputAvailableType(0, index) }) else {
            break;
        };
        let subtype = unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        if subtype != MFVideoFormat_NV12 {
            continue;
        }

        // 色彩声明必须与 Nv12Converter 的输出一致，否则 master 侧会偏色。
        // SAFETY: 属性键静态有效，媒体类型对象归本函数所有。
        unsafe {
            media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(config.width, config.height))?;
            media_type.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(config.fps, 1))?;
            media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            media_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            media_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            media_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            media_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        }
        return Ok(media_type);
    }

    Err(MfEncoderError::Nv12InputUnsupported)
}

/// 写入 ICodecAPI 高级参数。
///
/// 调用时机必须在 `SetOutputType` 之前：部分驱动在设置输出类型时
/// 就固化了码率控制模式，之后再改会返回 `E_NOTIMPL`。
fn apply_codec_options(
    codec_api: Option<&ICodecAPI>,
    config: &MfEncoderConfig,
    encoder_name: &str,
) {
    let Some(api) = codec_api else {
        return;
    };

    // 码控模式必须先写：硬件 MFT 的默认档位是「画质优先」，只写平均码率
    // 不构成上限，实测 3440x1440 会输出 137 Mbps。
    let rate_control_mode = std::env::var("SPECTER_MF_RC_MODE")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| *value <= 6)
        .unwrap_or(RATE_CONTROL_CBR);
    if rate_control_mode != RATE_CONTROL_CBR {
        tracing::warn!(encoder = %encoder_name, rate_control_mode, "诊断开关生效：覆盖码控模式");
    }
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonRateControlMode,
        rate_control_mode,
        encoder_name,
        "码控模式(CBR)",
    );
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
    // 编码速度档位：屏幕共享取最快档，把算力从画质挪到帧率。
    // 诊断开关 SPECTER_MF_QVS 可覆盖为任意 0..=100 的档位。
    let quality_vs_speed = std::env::var("SPECTER_MF_QVS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| *value <= 100)
        .unwrap_or(QUALITY_VS_SPEED_FASTEST);
    if quality_vs_speed != QUALITY_VS_SPEED_FASTEST {
        tracing::warn!(encoder = %encoder_name, quality_vs_speed, "诊断开关生效：覆盖编码速度档位");
    }
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonQualityVsSpeed,
        quality_vs_speed,
        encoder_name,
        "编码速度档位",
    );
    // 实时模式只接受 VT_BOOL，部分 MFT 会拒绝 UI4。
    let real_time = variant_bool(true);
    // SAFETY: GUID 是 MF 静态常量，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVEncCommonRealTime, &real_time) } {
        tracing::debug!(encoder = %encoder_name, %error, "编码器不支持实时模式，继续");
    }
    let skip_low_latency = std::env::var_os("SPECTER_MF_SKIP_LOWLATENCY").is_some();
    if !skip_low_latency {
        set_codec_u32(api, &CODECAPI_AVLowLatencyMode, 1, encoder_name, "低延迟模式");
    }
    set_codec_u32(api, &CODECAPI_AVEncMPVGOPSize, DEFAULT_GOP_SIZE, encoder_name, "GOP 上限");
    // 默认不写 AVScenarioInfo：见 SCENARIO_DISPLAY_REMOTING 的注释，
    // AMD 驱动在该场景标记下会对真实抓屏输入交出未填充的输出样本。
    // SPECTER_MF_SCENARIO=1 可重新打开，用于对其他驱动做对照测试。
    if scenario_info_enabled(std::env::var_os("SPECTER_MF_SCENARIO").as_deref()) {
        tracing::warn!(encoder = %encoder_name, "诊断开关生效：写入 AVScenarioInfo(显示远程)");
        set_codec_u32(
            api,
            &CODECAPI_AVScenarioInfo,
            SCENARIO_DISPLAY_REMOTING,
            encoder_name,
            "显示远程场景",
        );
    }
    set_codec_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0, encoder_name, "B 帧数量");

    // 诊断开关：QP / Quality / Usage 覆盖，用于验证 AMD MFT 上哪些码控入口真正生效。
    for (env_name, key, label) in [
        ("SPECTER_MF_ENCODE_QP", &CODECAPI_AVEncVideoEncodeQP, "固定 QP"),
        ("SPECTER_MF_MIN_QP", &CODECAPI_AVEncVideoMinQP, "最小 QP"),
        ("SPECTER_MF_MAX_QP", &CODECAPI_AVEncVideoMaxQP, "最大 QP"),
        ("SPECTER_MF_QUALITY", &CODECAPI_AVEncCommonQuality, "画质档位"),
        ("SPECTER_MF_USAGE", &CODECAPI_AVEncVideoUsage, "编码用途"),
    ] {
        if let Some(value) =
            std::env::var(env_name).ok().and_then(|raw| raw.trim().parse::<u32>().ok())
        {
            tracing::warn!(encoder = %encoder_name, option = label, value, "诊断开关生效：覆盖编码参数");
            set_codec_u32(api, key, value, encoder_name, label);
        }
    }

    // CABAC 在部分驱动里只接受 VT_BOOL，用 UI4 会被拒绝。
    let value = variant_bool(true);
    // SAFETY: GUID 静态有效，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVEncH264CABACEnable, &value) } {
        tracing::debug!(
            encoder = %encoder_name,
            %error,
            "编码器不支持 CABAC 开关，继续"
        );
    }
}

/// 是否把 `AVScenarioInfo` 写成「显示远程」。
///
/// 默认关闭：AMD 驱动在该场景标记下会对真实抓屏输入交出未填充的输出样本
/// （实测 RX580 3440x1440 只剩 6.4 fps 且大量 0xFF 垃圾帧）。只有显式
/// 设置 `SPECTER_MF_SCENARIO` 才打开，用于对其他驱动做对照测试。
fn scenario_info_enabled(raw: Option<&std::ffi::OsStr>) -> bool {
    raw.is_some()
}

/// 设置一个 UI4 类型的 ICodecAPI 参数；失败只记 debug 日志。
pub(crate) fn set_codec_u32(
    api: &ICodecAPI,
    key: &windows::core::GUID,
    value: u32,
    encoder_name: &str,
    label: &str,
) {
    let variant = variant_u32(value);
    // SAFETY: key 是 MF 静态 GUID，variant 在调用期间有效。
    if let Err(error) = unsafe { api.SetValue(key, &variant) } {
        tracing::debug!(
            encoder = %encoder_name,
            option = label,
            %error,
            "编码器不支持该参数，继续"
        );
    }
}

/// 回读一个 VT_UI4 类型的编码参数；不支持时由调用方决定怎么记。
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

/// 诊断：列出 MFT 通过 `ICodecAPI` 声明支持/可读的参数，辅助定位码控开关。
///
/// 仅在设置 `SPECTER_MF_DUMP_CODECAPI=1` 时调用一次，不影响正常编码路径。
fn log_codec_api_support(api: Option<&ICodecAPI>, encoder_name: &str) {
    use windows::Win32::Media::MediaFoundation as mf;
    let Some(api) = api else {
        tracing::info!(encoder = %encoder_name, "ICodecAPI 不可用，无法枚举参数");
        return;
    };
    let properties: [(&str, windows::core::GUID); 25] = [
        ("CommonRateControlMode", mf::CODECAPI_AVEncCommonRateControlMode),
        ("CommonMeanBitRate", mf::CODECAPI_AVEncCommonMeanBitRate),
        ("CommonMaxBitRate", mf::CODECAPI_AVEncCommonMaxBitRate),
        ("CommonMinBitRate", mf::CODECAPI_AVEncCommonMinBitRate),
        ("CommonBufferSize", mf::CODECAPI_AVEncCommonBufferSize),
        ("CommonMeanBitRateInterval", mf::CODECAPI_AVEncCommonMeanBitRateInterval),
        ("CommonQuality", mf::CODECAPI_AVEncCommonQuality),
        ("CommonQualityVsSpeed", mf::CODECAPI_AVEncCommonQualityVsSpeed),
        ("CommonRealTime", mf::CODECAPI_AVEncCommonRealTime),
        ("CommonLowLatency", mf::CODECAPI_AVEncCommonLowLatency),
        ("CommonAllowFrameDrops", mf::CODECAPI_AVEncCommonAllowFrameDrops),
        ("CommonMultipassMode", mf::CODECAPI_AVEncCommonMultipassMode),
        ("VideoCBRMotionTradeoff", mf::CODECAPI_AVEncVideoCBRMotionTradeoff),
        ("VideoEncodeQP", mf::CODECAPI_AVEncVideoEncodeQP),
        ("VideoEncodeFrameTypeQP", mf::CODECAPI_AVEncVideoEncodeFrameTypeQP),
        ("VideoMinQP", mf::CODECAPI_AVEncVideoMinQP),
        ("VideoMaxQP", mf::CODECAPI_AVEncVideoMaxQP),
        ("VideoRateControlParams", mf::CODECAPI_AVEncVideoRateControlParams),
        ("VideoMaxKeyframeDistance", mf::CODECAPI_AVEncVideoMaxKeyframeDistance),
        ("VideoMaxNumRefFrame", mf::CODECAPI_AVEncVideoMaxNumRefFrame),
        ("VideoMaxTemporalLayers", mf::CODECAPI_AVEncVideoMaxTemporalLayers),
        ("VideoContentType", mf::CODECAPI_AVEncVideoContentType),
        ("VideoUsage", mf::CODECAPI_AVEncVideoUsage),
        ("AdaptiveMode", mf::CODECAPI_AVEncAdaptiveMode),
        ("MPVGOPSize", mf::CODECAPI_AVEncMPVGOPSize),
    ];
    for (name, key) in properties {
        let key_ptr: *const windows::core::GUID = &key;
        // SAFETY: key 指向本栈上的 GUID，ICodecAPI 在调用期间有效。
        let supported = unsafe { api.IsSupported(key_ptr) }.is_ok();
        // SAFETY: 同上，GetValue 返回的 VARIANT 在本作用域内被释放。
        let value = unsafe { api.GetValue(key_ptr) }.ok();
        let summary = match &value {
            Some(v) => {
                // SAFETY: 逐类型尝试转换，仅读取 VARIANT 内的标量。
                let as_u32 = unsafe { VariantToUInt32(v) }.ok();
                let as_u64 = unsafe { windows::Win32::System::Variant::VariantToUInt64(v) }.ok();
                let as_bool = unsafe { VariantToBoolean(v) }.ok();
                format!("u32={as_u32:?} u64={as_u64:?} bool={as_bool:?}")
            }
            None => "unreadable".to_string(),
        };
        tracing::info!(
            encoder = %encoder_name,
            property = name,
            supported,
            value = %summary,
            "ICodecAPI 参数探测"
        );
    }
}

/// 把关键编码参数回读出来打日志，用于区分「参数没生效」与「编码器本身慢」。
///
/// `SetValue` 返回 S_OK 只表示编码器接受了写入请求，不代表它真的采用该值：
/// 驱动可能静默忽略，也可能在类型协商时重置。本机 RX 580 的
/// AMDh264Encoder 就是「返回成功但码流大小完全不变」的典型案例。
///
/// 只在初始化阶段调用两次（类型协商前后），不进编码循环，不会影响帧率。
fn log_codec_readback(api: Option<&ICodecAPI>, encoder_name: &str, stage: &str) {
    let Some(api) = api else {
        return;
    };
    // 每项单独容错：某个属性不支持不应该影响其余属性的回读。
    let rate_control = read_codec_u32(api, &CODECAPI_AVEncCommonRateControlMode).ok();
    let mean_bitrate = read_codec_u32(api, &CODECAPI_AVEncCommonMeanBitRate).ok();
    let max_bitrate = read_codec_u32(api, &CODECAPI_AVEncCommonMaxBitRate).ok();
    let buffer_size = read_codec_u32(api, &CODECAPI_AVEncCommonBufferSize).ok();
    let quality_vs_speed = read_codec_u32(api, &CODECAPI_AVEncCommonQualityVsSpeed).ok();
    let gop_size = read_codec_u32(api, &CODECAPI_AVEncMPVGOPSize).ok();
    let real_time = read_codec_bool(api, &CODECAPI_AVEncCommonRealTime).ok();

    tracing::info!(
        encoder = %encoder_name,
        stage = stage,
        // None 表示该属性不被编码器支持（GetValue 直接失败）。
        rate_control_mode = ?rate_control,
        mean_bitrate = ?mean_bitrate,
        max_bitrate = ?max_bitrate,
        buffer_size = ?buffer_size,
        quality_vs_speed = ?quality_vs_speed,
        gop_size = ?gop_size,
        real_time = ?real_time,
        "硬件编码器参数回读"
    );
}

/// 从输出媒体类型里读取 MPEG 序列头（通常就是 SPS/PPS）。
pub(crate) fn read_sequence_header(media_type: &IMFMediaType) -> Vec<u8> {
    // SAFETY: 只查询属性长度，不涉及外部内存。
    let Ok(size) = (unsafe { media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }) else {
        return Vec::new();
    };
    if size == 0 {
        return Vec::new();
    }

    let mut buffer = vec![0u8; size as usize];
    // SAFETY: 缓冲区长度与 GetBlobSize 返回值一致。
    match unsafe { media_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buffer, None) } {
        Ok(()) => buffer,
        Err(error) => {
            tracing::warn!(%error, "读取 MPEG 序列头失败，关键帧可能缺少 SPS/PPS");
            Vec::new()
        }
    }
}

/// 把两个 32 位值打包成 MF 常用的 64 位属性（高 32 位在前）。
pub(crate) fn pack_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// 构造 VT_UI4 类型的 VARIANT。
pub(crate) fn variant_u32(value: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { ulVal: value },
            }),
        },
    }
}

/// 构造 VT_BOOL 类型的 VARIANT。
pub(crate) fn variant_bool(value: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                // VARIANT_BOOL 用 -1 表示真、0 表示假（不是 1）。
                Anonymous: VARIANT_0_0_0 { boolVal: VARIANT_BOOL(if value { -1 } else { 0 }) },
            }),
        },
    }
}

/// 扫描 Annex-B 码流里的所有 NAL 单元。
///
/// 返回 `(起始码偏移, NAL 头偏移, NAL 类型)`。
/// 同时识别三字节与四字节起始码，四字节优先，避免把 `00 00 00 01`
/// 误判成从第二个字节开始的三字节起始码。
pub(crate) fn nal_positions(data: &[u8]) -> Vec<(usize, usize, u8)> {
    let mut positions = Vec::new();
    let mut index = 0usize;

    while index + START_CODE_LEN_3 <= data.len() {
        let has_four = index + START_CODE_LEN_4 <= data.len()
            && data[index] == 0
            && data[index + 1] == 0
            && data[index + 2] == 0
            && data[index + 3] == 1;
        let has_three = data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1;

        if has_four {
            let header = index + START_CODE_LEN_4;
            if header < data.len() {
                positions.push((index, header, data[header] & NAL_TYPE_MASK));
            }
            index = header;
        } else if has_three {
            let header = index + START_CODE_LEN_3;
            if header < data.len() {
                positions.push((index, header, data[header] & NAL_TYPE_MASK));
            }
            index = header;
        } else {
            index += 1;
        }
    }

    positions
}

/// 判断数据里是否至少有一个 Annex-B 起始码（三字节或四字节）。
///
/// 四字节起始码 0x00 00 00 01 自身包含三字节模式 0x00 00 01，
/// 因此只需要扫描三字节模式即可，不必单独判断。
pub(crate) fn has_annex_b_start_code(data: &[u8]) -> bool {
    if data.len() < START_CODE_LEN_3 {
        return false;
    }
    // 窗口长度固定为 3，最后一个可比较位置是 len - 3。
    (0..=data.len() - START_CODE_LEN_3)
        .any(|index| data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1)
}

/// 判断码流里是否含指定类型的 NAL。
pub(crate) fn contains_nal(data: &[u8], nal_type: u8) -> bool {
    nal_positions(data).iter().any(|(_, _, found)| *found == nal_type)
}

/// 从一段 Annex-B 数据里分别提取第一个 SPS 和第一个 PPS。
///
/// 返回的字节包含起始码，可以直接拼到 IDR 前面。
pub(crate) fn extract_parameter_sets(data: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let positions = nal_positions(data);
    let mut sps = None;
    let mut pps = None;

    for (order, (start, _, nal_type)) in positions.iter().enumerate() {
        // 每个 NAL 的终点是下一个起始码；最后一个 NAL 一直到数据末尾。
        let end =
            positions.get(order + 1).map(|(next_start, _, _)| *next_start).unwrap_or(data.len());
        if *nal_type == NAL_TYPE_SPS && sps.is_none() {
            sps = Some(data[*start..end].to_vec());
        } else if *nal_type == NAL_TYPE_PPS && pps.is_none() {
            pps = Some(data[*start..end].to_vec());
        }
    }

    (sps, pps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_duration_for_30fps_is_333333() {
        let config = MfEncoderConfig::new(1920, 1080, 30, DEFAULT_BITRATE_BPS);
        assert_eq!(config.frame_duration_100ns(), 333_333);
    }

    #[test]
    fn rejects_odd_frame_size() {
        let config = MfEncoderConfig::new(1921, 1080, 30, DEFAULT_BITRATE_BPS);
        assert!(matches!(config.validate(), Err(MfEncoderError::InvalidConfig(_))));
    }

    #[test]
    fn rejects_zero_fps() {
        let config = MfEncoderConfig::new(1920, 1080, 0, DEFAULT_BITRATE_BPS);
        assert!(matches!(config.validate(), Err(MfEncoderError::InvalidConfig(_))));
    }

    #[test]
    fn variant_u32_carries_value() {
        let variant = variant_u32(7);
        // SAFETY: 我们刚构造的就是 VT_UI4 分支，读取该分支合法。
        unsafe {
            assert_eq!(variant.Anonymous.Anonymous.vt, VT_UI4);
            assert_eq!(variant.Anonymous.Anonymous.Anonymous.ulVal, 7);
        }
    }

    #[test]
    fn variant_bool_uses_minus_one() {
        let variant = variant_bool(true);
        // SAFETY: 我们刚构造的就是 VT_BOOL 分支，读取该分支合法。
        unsafe {
            assert_eq!(variant.Anonymous.Anonymous.vt, VT_BOOL);
            assert_eq!(variant.Anonymous.Anonymous.Anonymous.boolVal.0, -1);
        }
    }

    #[test]
    fn detects_sps_pps_and_idr() {
        // 四字节起始码 + SPS，三字节起始码 + PPS，四字节起始码 + IDR。
        let stream = [0u8, 0, 0, 1, 0x67, 0x01, 0x02, 0, 0, 1, 0x68, 0x03, 0, 0, 0, 1, 0x65, 0x04];
        assert!(contains_nal(&stream, NAL_TYPE_SPS));
        assert!(contains_nal(&stream, NAL_TYPE_PPS));
        assert!(contains_nal(&stream, NAL_TYPE_IDR));
        assert!(!contains_nal(&stream, 1));
    }

    #[test]
    fn four_byte_start_code_is_not_double_counted() {
        let stream = [0u8, 0, 0, 1, 0x65, 0xAA];
        let positions = nal_positions(&stream);
        assert_eq!(positions.len(), 1);
        assert_eq!(positions.first().map(|(start, _, _)| *start), Some(0));
    }

    #[test]
    fn rejects_payload_without_start_code() {
        let garbage = [0x00u8, 0xFF, 0xFF, 0xFF, 0xFF];
        assert!(!has_annex_b_start_code(&garbage));
        assert!(has_annex_b_start_code(&[0, 0, 1, 0x65]));
        assert!(has_annex_b_start_code(&[0, 0, 0, 1, 0x67]));
        // 起始码出现在中间也算合法：编码器可能把 AUD 放在最前面。
        assert!(has_annex_b_start_code(&[0x09, 0x10, 0, 0, 1, 0x65]));
    }

    #[test]
    fn extracts_parameter_sets_with_start_codes() {
        let stream = [0u8, 0, 0, 1, 0x67, 0x11, 0, 0, 1, 0x68, 0x22];
        let (sps, pps) = extract_parameter_sets(&stream);
        assert_eq!(sps.as_deref(), Some(&[0u8, 0, 0, 1, 0x67, 0x11][..]));
        assert_eq!(pps.as_deref(), Some(&[0u8, 0, 1, 0x68, 0x22][..]));
    }

    #[test]
    fn scenario_info_is_off_by_default() {
        use std::ffi::OsStr;
        // 默认路径绝不能写 AVScenarioInfo：这是 RX580 垃圾帧的直接诱因。
        assert!(!scenario_info_enabled(None));
        // 只有显式打开诊断开关才写，供其他驱动做对照测试。
        assert!(scenario_info_enabled(Some(OsStr::new("1"))));
    }

    #[test]
    fn pack_pair_puts_high_word_first() {
        assert_eq!(pack_pair(1920, 1080), (1920u64 << 32) | 1080);
    }
}
