//! Media Foundation 硬件 H.264 编码器（S6）。
//!
//! 输入是 `Nv12Converter` 产出的 D3D11 NV12 纹理，输出是 Annex-B 码流。
//! 默认链路：DXGI 复制 → GPU 转 NV12 → 12 张独立 2D NV12 纹理池
//! （`RENDER_TARGET | SHADER_RESOURCE`）→ `MFCreateDXGISurfaceBuffer` 显存直通
//! 硬件编码；[`MfH264Encoder::new_cpu_input`] 保留为显式回读/看门狗降级路径
//! （NV12 回读到 CPU 后再进硬件编码器）。
//!
//! 模块拆分：
//! - `mod.rs`：`MfH264Encoder` 运行期生命周期、帧提交、事件轮询与动态码率；
//! - `configure.rs`：MFT 枚举、媒体类型协商、`ICodecAPI` 参数与 VARIANT 工具；
//! - `sample.rs`：`IMFSample` → Annex-B 解包、SPS/PPS 补齐与 NAL 扫描；
//! - `diag.rs`：仅在 debug/test 构建启用的驱动诊断环境变量与抽检日志。
#![allow(unsafe_code)]

mod configure;
mod diag;
mod sample;

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI,
    IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFSample, IMFTransform,
    METransformHaveOutput, METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_EVENT_FLAG_NO_WAIT, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMemoryBuffer, MFCreateSample, MFSTARTUP_FULL, MFShutdown,
    MFStartup, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_OUTPUT_DATA_BUFFER,
};
use windows::core::Interface;

use super::mf_software_encoder::Nv12Readback;

use self::configure::{MILLIS_PER_SECOND, RATE_CONTROL_BUFFER_MS, read_codec_u32};

pub(crate) use self::configure::{
    activate_name, enumerate_encoders, pack_pair, read_sequence_header, set_codec_u32,
    variant_bool, variant_u32,
};
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use self::sample::{
    contains_nal, ensure_parameter_sets, extract_parameter_sets, has_annex_b_start_code,
    nal_positions,
};
pub(crate) use self::sample::{packet_from_sample, remember_parameter_sets};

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

/// H.264 High Profile 的 `MF_MT_MPEG2_PROFILE` 取值。
pub(crate) const H264_PROFILE_HIGH: u32 = 100;

/// H.264 Main Profile 的取值，High 不被支持时回退。
pub(crate) const H264_PROFILE_MAIN: u32 = 77;

/// 枚举可用媒体类型的上限，防止驱动返回异常时死循环。
pub(crate) const MAX_MEDIA_TYPE_CANDIDATES: u32 = 32;

/// 等待编码器事件时的轮询间隔。
///
/// GetEvent 本身是阻塞调用，必须传 MF_EVENT_FLAG_NO_WAIT 才符合轮询语义；
/// 1 毫秒轮询在 30 帧场景下开销可以忽略，又能及时响应。
const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(1);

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
        let pool_size = diag::input_buffer_pool_size();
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
            match configure::configure_candidate(activate, &device_manager, config) {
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
        diag::maybe_probe_input_buffer(buffer, self.frames_submitted);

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
        if let PacketOutcome::Packet(packet) = &outcome
            && packet.keyframe
        {
            remember_parameter_sets(&mut self.sequence_header, &packet.data);
        }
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
