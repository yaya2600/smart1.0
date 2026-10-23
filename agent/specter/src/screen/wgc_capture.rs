//! Windows Graphics Capture（WGC）主屏采集。
//!
//! 为什么需要它：虚拟机 / 服务器只有 “Microsoft Basic Display Adapter” 时，
//! DXGI Desktop Duplication 直接返回 `DXGI_ERROR_UNSUPPORTED`；退回 GDI 后
//! 单帧 BitBlt 实测约 160 ms（约 6 fps），桌面明显卡顿。WGC 走 DWM 提供的
//! GPU 纹理，单帧回读到 CPU 只要约 6 ms，是这类机器上唯一能把帧率拉回
//! 可用范围的系统自带方案。
//!
//! 实现参考 `D:\claude\ryl\plugins\remote-screen\shared\capture\WgcCapturer.cpp`：
//! - `CreateFreeThreaded` 创建帧池，不依赖 UI 线程的消息泵；
//! - 每次抓帧把 `TryGetNextFrame` 排空到最新一帧，绝不排队追旧画面；
//! - 没有新帧时返回 [`WgcOutcome::NoChange`]，由上层复用上一帧 NV12。
//!
//! 只采主屏：`MonitorFromPoint((0,0), MONITOR_DEFAULTTOPRIMARY)`。
//! NV12 要求宽高为偶数，这里把采集区域向下取整到偶数，最多各丢 1 像素。
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoGetActivationFactory, RoInitialize};
use windows::core::{HSTRING, Interface};

/// 每像素字节数：WGC 固定输出 32bpp BGRA。
const BYTES_PER_PIXEL: usize = 4;

/// 最小可编码边长，单位像素。
///
/// NV12 的色度平面按 2×2 采样，宽高必须为偶数且至少为 2。
const MIN_CAPTURE_EDGE: u32 = 2;

/// 帧池缓冲区数量。
///
/// 2 个即可：我们每次都会排空到最新帧，缓冲区越多只会增加延迟。
const FRAME_POOL_BUFFERS: i32 = 2;

/// 无帧时的轮询间隔。
///
/// 上层按 33 ms 节拍调用，正常情况下第一轮就能拿到帧；这里只服务
/// 调用方显式要求等待的场景，1 ms 足够细且不会空转烧 CPU。
const POLL_INTERVAL: Duration = Duration::from_millis(1);

/// 创建设备时请求的特性等级，从高到低尝试。
const FEATURE_LEVELS: [D3D_FEATURE_LEVEL; 3] =
    [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];

/// WGC 采集错误。
#[derive(Debug, thiserror::Error)]
pub enum WgcCaptureError {
    /// WinRT / D3D11 调用失败，错误码是 HRESULT。
    #[error("WGC {stage} 失败（HRESULT 0x{code:08X}）")]
    Platform {
        /// 失败阶段名，例如 `CreateForMonitor` / `CreateFreeThreaded`。
        stage: &'static str,
        /// `windows::core::Error::code()` 的原始 HRESULT。
        code: u32,
    },

    /// 主屏尺寸非法：无头会话、会话 0 或显示服务异常。
    #[error("WGC 主屏尺寸非法：{width}x{height}")]
    InvalidDimensions {
        /// 采集项报告的宽度，单位像素。
        width: i32,
        /// 采集项报告的高度，单位像素。
        height: i32,
    },
}

/// 一帧 WGC 画面：CPU 内存里的 BGRA 像素 + 尺寸。
///
/// 切片借用采集器内部的紧凑缓冲区，下一次 `capture()` 会覆盖它；
/// 调用方必须在同一轮里把数据转成 NV12 或拷走。
pub struct WgcFrame<'a> {
    /// BGRA、top-down、紧密排列的像素。
    pixels: &'a [u8],
    /// 帧宽度，单位像素，已向下取整到偶数。
    width: u32,
    /// 帧高度，单位像素，已向下取整到偶数。
    height: u32,
}

impl WgcFrame<'_> {
    /// BGRA 像素切片，长度 = width × height × 4。
    pub fn pixels(&self) -> &[u8] {
        self.pixels
    }

    /// 帧宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 帧高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }
}

/// 一次抓帧的结果。
///
/// 桌面静止时 WGC 不会产生新帧，这不是错误；上层应复用上一帧继续编码，
/// 而不是把采集当成失败去重建整条管道。
pub enum WgcOutcome<'a> {
    /// 抓到了新画面。
    Frame(WgcFrame<'a>),
    /// 本次没有新画面。
    NoChange,
}

/// WGC 主屏采集器。
///
/// 设备、帧池、采集会话、暂存纹理都在构造时创建并复用；分辨率变化时
/// 由 [`Self::sync_geometry`] 重建帧池与暂存纹理。
pub struct WgcCapture {
    /// WinRT 采集项，绑定主显示器。
    item: GraphicsCaptureItem,
    /// WinRT 包装后的 D3D11 设备，帧池创建时使用。
    d3d_device: IDirect3DDevice,
    /// 原始 D3D11 设备，上层软件编码器复用它创建纹理。
    device: ID3D11Device,
    /// 原始 D3D11 立即上下文。
    context: ID3D11DeviceContext,
    /// 自由线程帧池，不依赖 UI 消息泵。
    frame_pool: Direct3D11CaptureFramePool,
    /// 采集会话，Drop 时关闭。
    session: GraphicsCaptureSession,
    /// 从 GPU 回读用的 staging 纹理，尺寸为向下取整后的偶数宽高。
    staging: ID3D11Texture2D,
    /// 回读后按行重排的紧凑 BGRA 缓冲区。
    tight: Vec<u8>,
    /// 采集宽度，单位像素，偶数。
    width: u32,
    /// 采集高度，单位像素，偶数。
    height: u32,
    /// 采集项原始宽度，单位像素；创建帧池时必须用原始尺寸。
    item_width: i32,
    /// 采集项原始高度，单位像素；创建帧池时必须用原始尺寸。
    item_height: i32,
}

impl WgcCapture {
    /// 创建主屏 WGC 采集器。
    pub fn new() -> Result<Self, WgcCaptureError> {
        // WGC 是 WinRT API，必须先初始化 COM 公寓。
        // 已经初始化过时返回 S_FALSE；若当前线程是 STA 会返回
        // RPC_E_CHANGED_MODE，这两种情况都可以继续使用 WGC。
        // SAFETY: RoInitialize 只影响当前线程的 COM 公寓，没有指针参数。
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        let (device, context) = create_d3d_device()?;
        // SAFETY: device 是有效的 D3D11 设备；cast 失败会返回 Err。
        let dxgi_device: IDXGIDevice = device.cast().map_err(|error| {
            WgcCaptureError::Platform { stage: "IDXGIDevice", code: error.code().0 as u32 }
        })?;
        // SAFETY: 入参是有效的 DXGI 设备，返回值由本函数持有。
        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|error| {
                WgcCaptureError::Platform {
                    stage: "CreateDirect3D11DeviceFromDXGIDevice",
                    code: error.code().0 as u32,
                }
            })?;
        let d3d_device: IDirect3DDevice = inspectable.cast().map_err(|error| {
            WgcCaptureError::Platform { stage: "IDirect3DDevice", code: error.code().0 as u32 }
        })?;

        // 主屏原点恒为 (0,0)，MONITOR_DEFAULTTOPRIMARY 取默认主显示器。
        // SAFETY: MonitorFromPoint 只读取系统显示拓扑，没有副作用。
        let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        if monitor.0.is_null() {
            return Err(WgcCaptureError::Platform {
                stage: "MonitorFromPoint",
                // SAFETY: GetLastError 只读取当前线程的错误码，没有参数。
                code: unsafe { windows::Win32::Foundation::GetLastError() }.0,
            });
        }

        let interop: IGraphicsCaptureItemInterop = unsafe {
            RoGetActivationFactory(&HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureItem"))
        }
        .map_err(|error| WgcCaptureError::Platform {
            stage: "RoGetActivationFactory",
            code: error.code().0 as u32,
        })?;
        // SAFETY: monitor 来自 MonitorFromPoint，interop 来自上面的激活工厂。
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(monitor) }.map_err(|error| {
                WgcCaptureError::Platform { stage: "CreateForMonitor", code: error.code().0 as u32 }
            })?;

        let size = item.Size().map_err(|error| WgcCaptureError::Platform {
            stage: "GraphicsCaptureItem::Size",
            code: error.code().0 as u32,
        })?;
        let (width, height) = normalize_size(size.Width, size.Height)?;

        let frame_pool = create_frame_pool(&d3d_device, size)?;
        let (session, staging) =
            create_session_and_staging(&frame_pool, &item, &device, width, height)?;

        tracing::info!(
            item_width = size.Width,
            item_height = size.Height,
            width,
            height,
            "WGC 主屏采集已就绪（GPU 纹理 → staging 回读 → CPU NV12）"
        );

        Ok(Self {
            item,
            d3d_device,
            device,
            context,
            frame_pool,
            session,
            staging,
            tight: vec![0; pixel_buffer_len(width, height)],
            width,
            height,
            item_width: size.Width,
            item_height: size.Height,
        })
    }

    /// 检查采集项尺寸是否变化；变化时重建帧池、会话和暂存纹理。
    ///
    /// 返回 `true` 表示尺寸变了，上层必须同步重建 CPU 转换器和编码器。
    pub fn sync_geometry(&mut self) -> Result<bool, WgcCaptureError> {
        let size = self.item.Size().map_err(|error| WgcCaptureError::Platform {
            stage: "GraphicsCaptureItem::Size",
            code: error.code().0 as u32,
        })?;
        if size.Width == self.item_width && size.Height == self.item_height {
            return Ok(false);
        }

        let (width, height) = normalize_size(size.Width, size.Height)?;
        let frame_pool = create_frame_pool(&self.d3d_device, size)?;
        let (session, staging) =
            create_session_and_staging(&frame_pool, &self.item, &self.device, width, height)?;

        // 先建好新的再替换：中途失败时旧会话仍然可用，不会把流打死。
        self.frame_pool = frame_pool;
        self.session = session;
        self.staging = staging;
        self.width = width;
        self.height = height;
        self.item_width = size.Width;
        self.item_height = size.Height;
        self.tight.resize(pixel_buffer_len(width, height), 0);

        tracing::info!(
            item_width = size.Width,
            item_height = size.Height,
            width,
            height,
            "WGC 采集尺寸变化，帧池与会话已重建"
        );
        Ok(true)
    }

    /// 抓一帧主屏，返回 BGRA、top-down、紧密排列的像素。
    ///
    /// `timeout_ms` 为 0 时只取当前已就绪的帧；大于 0 时最多等待这么久。
    /// 桌面没有新画面时返回 [`WgcOutcome::NoChange`]。
    pub fn capture(&mut self, timeout_ms: u32) -> Result<WgcOutcome<'_>, WgcCaptureError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let mut latest: Option<ID3D11Texture2D> = None;

        // 排空到最新一帧：WGC 在画面变化快时会积攒多帧，只追最新帧
        // 才能保证实时性，旧帧直接丢弃（关闭引用即可）。
        loop {
            match self.frame_pool.TryGetNextFrame() {
                Ok(frame) => {
                    let surface = frame.Surface().map_err(|error| {
                        let _ = frame.Close();
                        WgcCaptureError::Platform {
                            stage: "Direct3D11CaptureFrame::Surface",
                            code: error.code().0 as u32,
                        }
                    })?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|error| {
                        let _ = frame.Close();
                        WgcCaptureError::Platform {
                            stage: "IDirect3DDxgiInterfaceAccess",
                            code: error.code().0 as u32,
                        }
                    })?;
                    // SAFETY: access 来自当前帧的 Surface，GetInterface 返回的
                    // 纹理引用计数独立于帧对象，关闭帧后仍然有效。
                    let texture: ID3D11Texture2D =
                        unsafe { access.GetInterface() }.map_err(|error| {
                            let _ = frame.Close();
                            WgcCaptureError::Platform {
                                stage: "GetInterface<ID3D11Texture2D>",
                                code: error.code().0 as u32,
                            }
                        })?;
                    let _ = frame.Close();
                    latest = Some(texture);
                }
                Err(_) => {
                    if latest.is_some() {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Ok(WgcOutcome::NoChange);
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
            }
        }

        let Some(texture) = latest else {
            return Ok(WgcOutcome::NoChange);
        };
        self.copy_to_tight(&texture)?;
        Ok(WgcOutcome::Frame(WgcFrame {
            pixels: &self.tight,
            width: self.width,
            height: self.height,
        }))
    }

    /// 采集宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 采集高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// D3D11 设备只读引用，供软件编码器创建纹理。
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// D3D11 立即上下文只读引用。
    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    /// 把 GPU 纹理回读到 CPU，并按行压紧成 width × height × 4。
    fn copy_to_tight(&mut self, texture: &ID3D11Texture2D) -> Result<(), WgcCaptureError> {
        // 只拷贝偶数宽高区域，避免 NV12 转换时出现半行/半列。
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.width,
            bottom: self.height,
            back: 1,
        };
        // SAFETY: staging 与 texture 都是本对象持有的有效纹理，region 在
        // 两者的子资源范围内（width/height 已向下取整）。
        unsafe {
            self.context.CopySubresourceRegion(
                &self.staging,
                0,
                0,
                0,
                0,
                texture,
                0,
                Some(&region),
            );
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: staging 是 CPU 可读的 staging 纹理；Map 成功后必须 Unmap。
        unsafe { self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|error| WgcCaptureError::Platform {
                stage: "ID3D11DeviceContext::Map",
                code: error.code().0 as u32,
            })?;

        let row_bytes = self.width as usize * BYTES_PER_PIXEL;
        // SAFETY: mapped.pData 指向 staging 纹理的映射内存，RowPitch 是驱动
        // 保证的行跨度；逐行拷贝 row_bytes 字节不会越过映射区域。
        unsafe {
            for row in 0..self.height as usize {
                let source = (mapped.pData as *const u8).add(row * mapped.RowPitch as usize);
                let destination = self.tight.as_mut_ptr().add(row * row_bytes);
                std::ptr::copy_nonoverlapping(source, destination, row_bytes);
            }
            self.context.Unmap(&self.staging, 0);
        }
        Ok(())
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        // 先停采集再释放帧池，避免回调线程继续往已释放的对象投递帧。
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

/// 把采集项尺寸向下取整到偶数，并校验下限。
fn normalize_size(width: i32, height: i32) -> Result<(u32, u32), WgcCaptureError> {
    if width <= 0 || height <= 0 {
        return Err(WgcCaptureError::InvalidDimensions { width, height });
    }
    let width = (width as u32) & !1;
    let height = (height as u32) & !1;
    if width < MIN_CAPTURE_EDGE || height < MIN_CAPTURE_EDGE {
        return Err(WgcCaptureError::InvalidDimensions {
            width: width as i32,
            height: height as i32,
        });
    }
    Ok((width, height))
}

/// 一帧 BGRA 的字节数。
fn pixel_buffer_len(width: u32, height: u32) -> usize {
    width as usize * height as usize * BYTES_PER_PIXEL
}

/// 创建 D3D11 设备：硬件优先，失败退回 WARP。
fn create_d3d_device() -> Result<(ID3D11Device, ID3D11DeviceContext), WgcCaptureError> {
    let attempts = [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP];
    let mut last_code = 0u32;
    for driver in attempts {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        // SAFETY: 不传适配器表示由驱动类型决定设备；输出槽都是栈上变量，
        // 成功后 COM 对象由本函数持有并交给调用方。
        let result = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&FEATURE_LEVELS),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature_level),
                Some(&mut context),
            )
        };
        match result {
            Ok(()) => {
                if let (Some(device), Some(context)) = (device, context) {
                    tracing::info!(
                        driver = ?driver,
                        feature_level = feature_level.0,
                        "WGC 采集设备已创建"
                    );
                    return Ok((device, context));
                }
                last_code = 0;
            }
            Err(error) => {
                last_code = error.code().0 as u32;
                tracing::warn!(error = %error, ?driver, "创建 WGC 采集设备失败");
            }
        }
    }
    Err(WgcCaptureError::Platform { stage: "D3D11CreateDevice", code: last_code })
}

/// 按采集项原始尺寸创建自由线程帧池。
fn create_frame_pool(
    device: &IDirect3DDevice,
    size: SizeInt32,
) -> Result<Direct3D11CaptureFramePool, WgcCaptureError> {
    Direct3D11CaptureFramePool::CreateFreeThreaded(
        device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        FRAME_POOL_BUFFERS,
        size,
    )
    .map_err(|error| WgcCaptureError::Platform {
        stage: "Direct3D11CaptureFramePool::CreateFreeThreaded",
        code: error.code().0 as u32,
    })
}

/// 创建采集会话与 staging 回读纹理，并立即开始采集。
fn create_session_and_staging(
    frame_pool: &Direct3D11CaptureFramePool,
    item: &GraphicsCaptureItem,
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(GraphicsCaptureSession, ID3D11Texture2D), WgcCaptureError> {
    let session =
        frame_pool.CreateCaptureSession(item).map_err(|error| WgcCaptureError::Platform {
            stage: "Direct3D11CaptureFramePool::CreateCaptureSession",
            code: error.code().0 as u32,
        })?;
    // 黄色采集边框和鼠标指针都是“能关就关/能开就开”的可选能力：
    // 老系统返回 E_NOINTERFACE，不能因此让整条采集失败。
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(true);
    session.StartCapture().map_err(|error| WgcCaptureError::Platform {
        stage: "GraphicsCaptureSession::StartCapture",
        code: error.code().0 as u32,
    })?;

    let description = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    // SAFETY: 描述符是栈上变量，输出槽由本函数持有；成功后纹理归调用方。
    unsafe { device.CreateTexture2D(&description, None, Some(&mut staging)) }.map_err(|error| {
        WgcCaptureError::Platform {
            stage: "ID3D11Device::CreateTexture2D(staging)",
            code: error.code().0 as u32,
        }
    })?;
    let staging = staging.ok_or(WgcCaptureError::Platform {
        stage: "ID3D11Device::CreateTexture2D(staging) 返回空",
        code: 0,
    })?;
    Ok((session, staging))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 尺寸必须向下取整到偶数，NV12 才能正常编码。
    #[test]
    fn normalize_size_rounds_down_to_even() {
        assert_eq!(normalize_size(1280, 800).ok(), Some((1280, 800)));
        assert_eq!(normalize_size(1365, 767).ok(), Some((1364, 766)));
    }

    /// 非法尺寸必须报错，不能把 0 宽高送进编码器。
    #[test]
    fn normalize_size_rejects_non_positive() {
        assert!(normalize_size(0, 800).is_err());
        assert!(normalize_size(1280, -1).is_err());
        assert!(normalize_size(1, 1).is_err());
    }

    /// 像素缓冲区长度按 4 字节/像素计算。
    #[test]
    fn pixel_buffer_len_matches_bgra() {
        assert_eq!(pixel_buffer_len(2, 2), 16);
        assert_eq!(pixel_buffer_len(1280, 800), 1280 * 800 * 4);
    }
}
