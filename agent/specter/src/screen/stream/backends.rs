//! 屏幕流采集后端（DXGI / WGC / GDI）与帧转换器（GPU / CPU）封装。
//!
//! 把具体采集 API、颜色空间转换器与 WARP 设备创建从 `ScreenStreamer` 主循环里
//! 拆出来，保持状态机只面向统一的 `CaptureBackend` / `FrameConverter` 接口。
#![allow(unsafe_code)]

use red_cell_common::demon::{ScreenFrame, ScreenFrameFlags};
use tracing::{info, warn};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE270,
};

use super::super::dxgi_capture::DxgiCapture;
use super::super::encoder::ScreenEncoder;
use super::super::gdi_capture::GdiCapture;
use super::super::mf_encoder::{EncodedPacket, MfEncoderConfig};
use super::super::nv12_converter::{Nv12Converter, Nv12ConverterError};
use super::super::nv12_cpu_converter::{Nv12CpuConverter, nv12_buffer_len};
use super::super::wgc_capture::WgcCapture;
use super::ScreenStreamError;
use super::adaptive::{align_nv12_dimension, apply_max_height_cap, recommended_bitrate_bps};

/// 旋转 90°/270° 时，旋转后的宽高与采集纹理互换。
pub(super) fn rotation_swaps_dimensions(rotation: DXGI_MODE_ROTATION) -> bool {
    rotation == DXGI_MODE_ROTATION_ROTATE90 || rotation == DXGI_MODE_ROTATION_ROTATE270
}

/// 把一帧已编码码流包装成线上帧。
///
/// 阶段 1a 不拆分片：`fragment_index = 0`、`fragment_total = 1`。
/// 抽成自由函数是为了让字段映射可以脱离 DXGI 做单元测试。
pub(super) fn packet_to_screen_frame(
    frame_seq: u32,
    capture_ts_us: u64,
    packet: EncodedPacket,
    is_hardware: bool,
) -> ScreenFrame {
    let base_flags =
        if packet.keyframe { ScreenFrameFlags::keyframe() } else { ScreenFrameFlags::default() };
    let flags = base_flags.with_encoder(is_hardware);
    ScreenFrame {
        frame_seq,
        capture_ts_us,
        flags,
        fragment_index: 0,
        fragment_total: 1,
        // 直接移走编码器产出的码流缓冲，避免每帧再做一次整包 clone。
        payload: packet.data,
    }
}

/// 创建 D3D11 WARP 设备时请求的特性等级。
///
/// WARP 支持 11_0；保留 10_1 是为了兼容极老的 Windows 运行时。
const WARP_FEATURE_LEVELS: [windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL; 2] =
    [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];

/// 采集后端：DXGI 优先，WGC 次选，GDI 最后兜底。
///
/// 用枚举而不是多个可空字段，保证「当前到底在走哪条路」只有一种合法状态。
pub(super) enum CaptureBackend {
    /// DXGI Desktop Duplication，正常硬件机器走这条。
    Dxgi(DxgiCapture),
    /// Windows Graphics Capture，DXGI 不支持的虚拟机 / Basic Display 走这条。
    Wgc(WgcBackend),
    /// GDI BitBlt，WGC 也不可用时的最后兜底。
    Gdi(GdiBackend),
}

/// WGC 后端的完整状态。
///
/// WGC 输出 GPU 纹理，回读后是 CPU 上的 BGRA；转换与编码都在 CPU / 软件
/// 编码器上完成，和 GDI 兜底共用同一套已验证的下游链路。
pub(super) struct WgcBackend {
    /// WGC 主屏采集器。
    pub(super) capture: WgcCapture,
    /// CPU 版 BGRA → NV12 转换器。
    pub(super) cpu_converter: Nv12CpuConverter,
    /// 最近一帧 NV12。桌面静止时 WGC 不再产生新帧，重复提交它避免黑屏。
    pub(super) last_nv12: Vec<u8>,
}

impl WgcBackend {
    /// 采集宽度，单位像素。
    pub(super) fn width(&self) -> u32 {
        self.capture.width()
    }

    /// 采集高度，单位像素。
    pub(super) fn height(&self) -> u32 {
        self.capture.height()
    }

    /// WGC 使用的 D3D11 设备。
    pub(super) fn device(&self) -> &ID3D11Device {
        self.capture.device()
    }

    /// WGC 使用的 D3D11 设备上下文。
    pub(super) fn context(&self) -> &ID3D11DeviceContext {
        self.capture.context()
    }
}

/// GDI 兜底后端的完整状态。
///
/// 像素从 BitBlt 出来就在 CPU 内存里，因此转换也在 CPU 上做；
/// WARP 设备只留给软件编码器创建暂存纹理，不参与画面转换。
pub(super) struct GdiBackend {
    /// BitBlt + GetDIBits 采集器。
    pub(super) capture: GdiCapture,
    /// CPU 版 BGRA → NV12 转换器。
    pub(super) cpu_converter: Nv12CpuConverter,
    /// WARP 设备；软件编码器构造时需要它创建暂存纹理。
    device: ID3D11Device,
    /// WARP 设备上下文。
    context: ID3D11DeviceContext,
}

impl GdiBackend {
    /// 当前采集宽度，单位像素。
    pub(super) fn width(&self) -> u32 {
        self.capture.width()
    }

    /// 当前采集高度，单位像素。
    pub(super) fn height(&self) -> u32 {
        self.capture.height()
    }

    /// WARP 设备的只读引用。
    pub(super) fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// WARP 设备上下文的只读引用。
    pub(super) fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }
}

impl CaptureBackend {
    /// 当前后端的 D3D11 设备。
    pub(super) fn device(&self) -> &ID3D11Device {
        match self {
            Self::Dxgi(capture) => capture.device(),
            Self::Wgc(backend) => backend.device(),
            Self::Gdi(backend) => backend.device(),
        }
    }

    /// 当前后端的 D3D11 设备上下文。
    pub(super) fn context(&self) -> &ID3D11DeviceContext {
        match self {
            Self::Dxgi(capture) => capture.context(),
            Self::Wgc(backend) => backend.context(),
            Self::Gdi(backend) => backend.context(),
        }
    }

    /// 采集宽度，单位像素。
    pub(super) fn width(&self) -> u32 {
        match self {
            Self::Dxgi(capture) => capture.width(),
            Self::Wgc(backend) => backend.width(),
            Self::Gdi(backend) => backend.width(),
        }
    }

    /// 采集高度，单位像素。
    pub(super) fn height(&self) -> u32 {
        match self {
            Self::Dxgi(capture) => capture.height(),
            Self::Wgc(backend) => backend.height(),
            Self::Gdi(backend) => backend.height(),
        }
    }

    /// 显示器旋转方向；GDI 路径不读旋转信息，按 0° 处理。
    pub(super) fn rotation(&self) -> DXGI_MODE_ROTATION {
        match self {
            Self::Dxgi(capture) => capture.rotation(),
            // WGC 交给我们的已经是合成后的画面，不需要再单独处理旋转。
            Self::Wgc(_) => DXGI_MODE_ROTATION_IDENTITY,
            Self::Gdi(_) => DXGI_MODE_ROTATION_IDENTITY,
        }
    }

    /// 后端名称，只用于日志。
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Dxgi(_) => "dxgi",
            Self::Wgc(_) => "wgc",
            Self::Gdi(_) => "gdi",
        }
    }

    /// 当前采集的显示器下标（0=主屏）；非 DXGI 兜底后端恒返回 0。
    pub(super) fn monitor_index(&self) -> u8 {
        match self {
            Self::Dxgi(capture) => u8::try_from(capture.monitor_index()).unwrap_or(0),
            Self::Wgc(_) | Self::Gdi(_) => 0,
        }
    }

    /// 检测到的显示器总数；非 DXGI 兜底后端恒返回 1。
    pub(super) fn monitor_count(&self) -> u8 {
        match self {
            Self::Dxgi(capture) => u8::try_from(capture.monitor_count()).unwrap_or(1).max(1),
            Self::Wgc(_) | Self::Gdi(_) => 1,
        }
    }

    /// 当前显示器在虚拟桌面坐标系中的矩形区域（供 2600 输入坐标映射）。
    pub(super) fn desktop_rect(&self) -> Option<(i32, i32, i32, i32)> {
        match self {
            Self::Dxgi(capture) => Some(capture.desktop_rect().as_tuple()),
            Self::Wgc(_) | Self::Gdi(_) => None,
        }
    }
}

/// 帧转换器：DXGI 路径走 GPU，GDI 路径走 CPU。
///
/// 两条路的输入和输出布局不同：DXGI 给的是 GPU 纹理，GDI 给的是 CPU 内存。
/// 用枚举把「转换器类型」显式绑定到采集后端，避免把 CPU 帧误送进 GPU 路径。
pub(super) enum FrameConverter {
    /// GPU 版：BGRA 纹理 → NV12 纹理，像素不过 CPU。
    Gpu(Nv12Converter),
    /// CPU 版：BGRA 内存 → NV12 内存，供 GDI 兜底使用。
    Cpu(Nv12CpuConverter),
}

impl FrameConverter {
    /// 转换后宽度，单位像素。
    pub(super) fn width(&self) -> u32 {
        match self {
            Self::Gpu(converter) => converter.width(),
            Self::Cpu(converter) => converter.width(),
        }
    }

    /// 转换后高度，单位像素。
    pub(super) fn height(&self) -> u32 {
        match self {
            Self::Gpu(converter) => converter.height(),
            Self::Cpu(converter) => converter.height(),
        }
    }

    /// 转换器类型，只用于日志。
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Gpu(_) => "gpu",
            Self::Cpu(_) => "cpu",
        }
    }

    /// 取 GPU 路径的输出纹理；CPU 路径恒为 `None`。
    pub(super) fn gpu_texture(&self, slot: usize) -> Option<&ID3D11Texture2D> {
        match self {
            Self::Gpu(converter) => converter.texture(slot),
            Self::Cpu(_) => None,
        }
    }

    /// 取 GPU 路径指定槽位的纹理数组层号；CPU 路径恒为 `None`。
    pub(super) fn gpu_texture_slice(&self, slot: usize) -> Option<u32> {
        match self {
            Self::Gpu(converter) => converter.slice_index(slot),
            Self::Cpu(_) => None,
        }
    }

    /// 下一次 GPU 转换要写入的槽位（纹理数组层）。
    pub(super) fn next_slot_index(&self) -> usize {
        match self {
            Self::Gpu(converter) => converter.next_slot_index(),
            Self::Cpu(_) => 0,
        }
    }

    /// NV12 输出槽位数量；CPU 路径恒为 1。
    pub(super) fn slot_count(&self) -> usize {
        match self {
            Self::Gpu(converter) => converter.slot_count(),
            Self::Cpu(_) => 1,
        }
    }

    /// 按需扩容一张 GPU 输出纹理；CPU 路径无池可扩。
    pub(super) fn grow_slot(&mut self) -> Result<Option<usize>, Nv12ConverterError> {
        match self {
            Self::Gpu(converter) => converter.grow_slot(),
            Self::Cpu(_) => Ok(None),
        }
    }

    /// 空闲回收尾部多余 GPU 输出纹理；CPU 路径没有纹理池。
    pub(super) fn shrink_slots(&mut self, target: usize) -> Result<usize, Nv12ConverterError> {
        match self {
            Self::Gpu(converter) => converter.shrink_to(target),
            Self::Cpu(_) => Ok(0),
        }
    }
    /// 把 DXGI 抓到的 BGRA 纹理转成 NV12；仅 GPU 路径可用。
    pub(super) fn convert_texture(
        &mut self,
        texture: &ID3D11Texture2D,
    ) -> Result<usize, ScreenStreamError> {
        match self {
            Self::Gpu(converter) => converter.convert(texture).map_err(ScreenStreamError::Convert),
            Self::Cpu(_) => {
                Err(ScreenStreamError::ConverterMode { expected: "gpu", actual: "cpu" })
            }
        }
    }
}

/// 按采集后端创建转换器与编码器。
///
/// - DXGI：GPU 转换器 + 硬件优先编码器；
/// - WGC / GDI：CPU 转换器 + 强制软件编码器。原因是这两条降级路径
///   面向的虚拟机 / Basic Display 环境不支持 `ID3D11VideoDevice`
///   （实测 `E_NOINTERFACE 0x80004002`），GPU 视频处理器建不出来。
///
/// `force_software` 只影响 DXGI 路径；WGC / GDI 路径本来就只能软件编码。
pub(super) fn build_components(
    capture: &CaptureBackend,
    force_software: bool,
    allow_zero_copy: bool,
    target_fps: u32,
    max_output_height: Option<u32>,
) -> Result<(FrameConverter, ScreenEncoder), ScreenStreamError> {
    // 传 0 让底层按实际输出分辨率 × 目标帧率自动计算最匹配的初始码率。
    build_components_at_bitrate(
        capture,
        force_software,
        allow_zero_copy,
        0,
        target_fps,
        max_output_height,
    )
}

/// 按指定码率、目标帧率与分辨率上限创建转换器与编码器。
///
/// 与 [`build_components`] 的唯一区别是码率可调，供自适应码率重建编码器
/// 时复用；采集后端与软件/硬件编码的选择规则完全一致。
pub(super) fn build_components_at_bitrate(
    capture: &CaptureBackend,
    force_software: bool,
    allow_zero_copy: bool,
    bitrate_bps: u32,
    target_fps: u32,
    max_output_height: Option<u32>,
) -> Result<(FrameConverter, ScreenEncoder), ScreenStreamError> {
    let width = capture.width();
    let height = capture.height();

    match capture {
        CaptureBackend::Dxgi(_) => {
            // 先按旋转后尺寸叠加用户分辨率上限：若不需要缩放就走原生转换器，
            // 需要缩放则在 GPU VideoProcessor 里直接下采样，不经过 CPU。
            let (base_width, base_height) = if rotation_swaps_dimensions(capture.rotation()) {
                (height, width)
            } else {
                (width, height)
            };
            let (out_width, out_height) =
                apply_max_height_cap(base_width, base_height, max_output_height);
            let converter = if out_width == align_nv12_dimension(base_width)
                && out_height == align_nv12_dimension(base_height)
            {
                Nv12Converter::new(
                    capture.device(),
                    capture.context(),
                    width,
                    height,
                    capture.rotation(),
                )?
            } else {
                Nv12Converter::new_scaled(
                    capture.device(),
                    capture.context(),
                    width,
                    height,
                    capture.rotation(),
                    out_width,
                    out_height,
                )?
            };
            let bitrate_bps = if bitrate_bps == 0 {
                recommended_bitrate_bps(converter.width(), converter.height(), target_fps)
            } else {
                bitrate_bps
            };
            let config = MfEncoderConfig::new(
                converter.width(),
                converter.height(),
                target_fps,
                bitrate_bps,
            );
            // force_software=true 用于硬件卡死看门狗：跳过硬件枚举。
            let encoder = if force_software {
                ScreenEncoder::new_software(capture.device(), capture.context(), config)?
            } else {
                ScreenEncoder::new_with_options(
                    capture.device(),
                    capture.context(),
                    config,
                    allow_zero_copy,
                )?
            };
            Ok((FrameConverter::Gpu(converter), encoder))
        }
        // WGC 和 GDI 的像素最终都在 CPU 内存里，走同一条转换与软件编码链路。
        CaptureBackend::Wgc(_) | CaptureBackend::Gdi(_) => {
            let bitrate_bps = if bitrate_bps == 0 {
                recommended_bitrate_bps(width, height, target_fps)
            } else {
                bitrate_bps
            };
            let config = MfEncoderConfig::new(width, height, target_fps, bitrate_bps);
            let converter = Nv12CpuConverter::new(width, height)?;
            let encoder = ScreenEncoder::new_software(capture.device(), capture.context(), config)?;
            Ok((FrameConverter::Cpu(converter), encoder))
        }
    }
}

/// 创建采集后端：先试 DXGI，再试 WGC，最后退回 GDI。
///
/// 参考 `D:\claude\ryl\plugins\remote-screen\shared\capture\ScreenCapturer.cpp`
/// 的降级顺序。失败原因必须完整记日志：现场就是靠 `0x887A0004` 才定位到
/// Basic Display Adapter 不支持 Desktop Duplication；WGC 在虚拟机上实测
/// 单帧回读约 6 ms，比 GDI 的 160 ms 快约 25 倍。
pub(super) fn create_capture_backend(
    monitor_index: usize,
) -> Result<CaptureBackend, ScreenStreamError> {
    // 排障开关：真机 DXGI 正常时也要能单独验证降级链路，
    // 否则兜底代码只有到虚拟机上才会第一次执行。
    const H_SCREEN_CAPTURE: u64 = crate::strhash::fnv1a64(b"SPECTER_SCREEN_CAPTURE");
    match crate::strhash::env_var_hashed(H_SCREEN_CAPTURE).and_then(|v| v.into_string().ok()) {
        Some(value) if value.eq_ignore_ascii_case("gdi") => {
            warn!("SPECTER_SCREEN_CAPTURE=gdi：按配置强制使用 GDI 兜底采集");
            return create_gdi_backend();
        }
        Some(value) if value.eq_ignore_ascii_case("wgc") => {
            warn!("SPECTER_SCREEN_CAPTURE=wgc：按配置强制使用 WGC 采集");
            return create_wgc_backend().map(CaptureBackend::Wgc);
        }
        _ => {}
    }

    match DxgiCapture::new_for_monitor(monitor_index) {
        Ok(capture) => Ok(CaptureBackend::Dxgi(capture)),
        Err(error) => {
            warn!(
                error = %error,
                "DXGI 桌面采集初始化失败，改用 WGC 采集（分辨率与帧率不变）"
            );
            match create_wgc_backend() {
                Ok(backend) => Ok(CaptureBackend::Wgc(backend)),
                Err(wgc_error) => {
                    warn!(
                        error = %wgc_error,
                        "WGC 采集初始化失败，改用 GDI BitBlt 最后兜底"
                    );
                    create_gdi_backend()
                }
            }
        }
    }
}

/// 创建 WGC 后端：GPU 纹理采集 + CPU NV12 转换 + 软件编码。
pub(super) fn create_wgc_backend() -> Result<WgcBackend, ScreenStreamError> {
    let capture = WgcCapture::new()?;
    let width = capture.width();
    let height = capture.height();
    let cpu_converter = Nv12CpuConverter::new(width, height)?;
    let last_nv12 = vec![0; nv12_buffer_len(width, height)];
    info!(width, height, "WGC 采集已就绪（GPU 纹理 → staging 回读 → CPU NV12 → 软件 H.264）");
    Ok(WgcBackend { capture, cpu_converter, last_nv12 })
}

/// 创建 GDI 兜底后端：BitBlt 采集 + CPU NV12 转换 + WARP 软件编码。
pub(super) fn create_gdi_backend() -> Result<CaptureBackend, ScreenStreamError> {
    let capture = GdiCapture::new()?;
    let (device, context) = create_warp_device()?;
    let cpu_converter = Nv12CpuConverter::new(capture.width(), capture.height())?;
    info!(
        width = capture.width(),
        height = capture.height(),
        "GDI 兜底采集已就绪（BitBlt → CPU NV12 → 软件 H.264）"
    );
    Ok(CaptureBackend::Gdi(GdiBackend { capture, cpu_converter, device, context }))
}

/// 创建 D3D11 WARP 软件设备，供 GDI 兜底路径的软件编码器使用。
///
/// 为什么不用原来的适配器：Basic Display Adapter 连 `D3D11CreateDevice`
/// 都返回 `DXGI_ERROR_UNSUPPORTED`，只能走 WARP（CPU 光栅化）。
/// 先带 `VIDEO_SUPPORT` 尝试（部分机器能借此暴露视频能力），
/// 不支持时退回纯 BGRA；软件编码器只要求能创建 NV12 暂存纹理。
fn create_warp_device() -> Result<(ID3D11Device, ID3D11DeviceContext), ScreenStreamError> {
    /// 两次尝试的 (创建标志, 日志名称)。
    const ATTEMPTS: [(D3D11_CREATE_DEVICE_FLAG, &str); 2] = [
        (
            D3D11_CREATE_DEVICE_FLAG(
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 | D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0,
            ),
            "BGRA+VIDEO",
        ),
        (D3D11_CREATE_DEVICE_FLAG(D3D11_CREATE_DEVICE_BGRA_SUPPORT.0), "BGRA"),
    ];

    let mut last_message = String::from("未执行任何创建尝试");
    for (flags, label) in ATTEMPTS {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        // SAFETY: 不传适配器表示由驱动类型决定设备；输出槽都是栈上变量，
        // 成功后 COM 对象由本函数持有并交给调用方。
        let result = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE(std::ptr::null_mut()),
                flags,
                Some(&WARP_FEATURE_LEVELS),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature_level),
                Some(&mut context),
            )
        };
        match result {
            Ok(()) => match (device, context) {
                (Some(device), Some(context)) => {
                    info!(
                        flags = label,
                        feature_level = feature_level.0,
                        "已创建 D3D11 WARP 设备（GDI 兜底）"
                    );
                    return Ok((device, context));
                }
                _ => last_message = String::from("D3D11CreateDevice 成功但没有返回设备或上下文"),
            },
            Err(error) => {
                warn!(error = %error, flags = label, "创建 D3D11 WARP 设备失败");
                last_message = format!("{error}");
            }
        }
    }
    Err(ScreenStreamError::WarpDevice { message: last_message })
}
