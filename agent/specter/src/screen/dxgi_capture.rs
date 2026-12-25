//! Windows 主屏采集：DXGI Desktop Duplication。
//!
//! 设计要点：
//! - 只采「主屏」：挑桌面坐标覆盖 (0,0) 的那个输出；
//! - 全程 GPU 侧：`AcquireNextFrame` 拿到的就是显存里的纹理，不落 CPU；
//! - 一帧一释放：DXGI 规定拿到帧后必须 `ReleaseFrame`，否则下一次抓帧必失败。
#![allow(unsafe_code)]

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
    IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::{Error as WinError, Interface};

/// 判断 HRESULT 是否表示 GPU/DXGI 设备丢失或驱动重置，需要重建整条图形管线。
///
/// `DEVICE_REMOVED` / `DEVICE_RESET` / `DEVICE_HUNG` / `DRIVER_INTERNAL_ERROR`
/// 都意味着当前 `ID3D11Device` 已不可复用，继续在旧设备上重绑复制接口只会
/// 反复失败（实测报 `0x887A0005 GPU 设备实例已经暂停`）。
pub(crate) fn is_device_lost_code(code: windows::core::HRESULT) -> bool {
    code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
        || code == DXGI_ERROR_DEVICE_HUNG
        || code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
}

/// 判断任意 Win32/DXGI 错误是否属于 GPU 设备丢失类错误。
pub(crate) fn is_device_lost_error(error: &WinError) -> bool {
    is_device_lost_code(error.code())
}

/// `AcquireNextFrame` 的等待时长，单位毫秒。
///
/// 取 100ms 的理由：30fps 的帧间隔约 33ms，等 100ms 还没新帧说明桌面静止。
/// 用较短超时把「没有新画面」变成可返回的 `NoChange`，而不是让调用线程无限阻塞，
/// 上层才能在同一线程里处理暂停、断连、背压等状态。
pub const DXGI_ACQUIRE_TIMEOUT_MS: u32 = 100;

/// 枚举适配器时的上限。正常机器 1~3 个，取 8 是防御异常驱动无限返回。
const MAX_ADAPTERS: u32 = 8;

/// 单个适配器下枚举输出的上限。正常机器每个显卡 1~2 个输出，取 8 同理。
const MAX_OUTPUTS_PER_ADAPTER: u32 = 8;

/// 主屏判定用的桌面原点坐标。
const PRIMARY_ORIGIN: i32 = 0;

/// 初始化 D3D11 时请求的特性等级，从高到低尝试。
/// 11.0 是 Desktop Duplication 与视频处理器的稳妥基线，10.1 作为老显卡兜底。
const FEATURE_LEVELS: [windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL; 2] =
    [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];

/// 一次抓帧的结果。
pub enum CaptureOutcome {
    /// 抓到新画面。调用方用完必须调用 [`DxgiCapture::release`]。
    Frame(CapturedFrame),
    /// 超时：这段时间内桌面没有变化（包括只有鼠标移动的情况）。
    /// 不是错误，调用方可以稍后重试。
    NoChange,
    /// 复制会话失效：锁屏、切换分辨率、UAC 安全桌面、远程会话切换都会触发。
    /// 调用方需要丢弃本对象并重新 [`DxgiCapture::new`]。
    AccessLost,
}

/// 抓到的一帧桌面画面。
///
/// 内部持有 DXGI 桌面纹理的引用。**生命周期绑定在 [`DxgiCapture::release`] 之前**：
/// 释放后纹理对象还在，但内容不再保证有效。
pub struct CapturedFrame {
    /// 桌面纹理，格式为 BGRA8（DXGI Desktop Duplication 的固定输出格式）。
    texture: ID3D11Texture2D,
    /// 纹理宽度，单位像素。
    width: u32,
    /// 纹理高度，单位像素。
    height: u32,
    /// 自上次抓帧以来系统累积的刷新次数；大于 1 说明中间的画面被丢掉了。
    accumulated_frames: u32,
    /// 是否检测到受保护内容（如 DRM 播放器），此时对应区域可能是黑块。
    protected_content_masked_out: bool,
}

impl CapturedFrame {
    /// 返回桌面纹理。S5 的视频处理器直接以它为输入，不做显存到内存的拷贝。
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// 纹理宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 纹理高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 系统累积的刷新次数。大于 1 表示抓帧跟不上刷新率，中间帧已丢。
    pub fn accumulated_frames(&self) -> u32 {
        self.accumulated_frames
    }

    /// 这一帧是否包含受保护内容（抓到的画面可能是黑块）。
    pub fn protected_content_masked_out(&self) -> bool {
        self.protected_content_masked_out
    }
}

/// DXGI 采集的错误类型。
#[derive(Debug, thiserror::Error)]
pub enum DxgiCaptureError {
    /// 创建 DXGI 工厂失败，通常是系统组件异常。
    #[error("创建 DXGI 工厂失败：{0}")]
    FactoryCreation(#[source] WinError),

    /// 枚举不到任何显示输出，常见于无头服务器、会话 0 或显卡驱动异常。
    #[error("没有可用的显示输出（找不到主屏）")]
    NoOutput,

    /// 创建 D3D11 设备失败，常见于显卡驱动缺失或远程桌面会话。
    #[error("创建 D3D11 设备失败：{0}")]
    DeviceCreation(#[source] WinError),

    /// 系统返回成功但没给出对象，属于驱动行为异常。
    #[error("系统未返回 {0}，D3D11/DXGI 调用结果不完整")]
    Incomplete(&'static str),

    /// 当前没有可用的桌面复制会话（初始化失败或重绑尚未成功）。
    #[error("桌面复制会话不可用，需要重新绑定")]
    SessionUnavailable,

    /// 建立桌面复制会话失败。
    /// 常见 HRESULT：`DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` 表示复制会话已满（系统上限 4 个），
    /// `E_UNEXPECTED` 表示当前不是可交互的桌面会话（例如服务运行在会话 0）。
    #[error("建立桌面复制会话失败：{0}")]
    DuplicationCreation(#[source] WinError),

    /// 抓帧失败，且不是超时或会话失效（这两类走正常返回值）。
    #[error("抓帧失败：{0}")]
    Acquire(#[source] WinError),

    /// GPU/DXGI 设备丢失、暂停或驱动重置，需要重建整条采集与编码管线。
    #[error("GPU 设备丢失或暂停：{0}")]
    DeviceLost(#[source] WinError),

    /// 桌面资源无法转换成 2D 纹理。
    #[error("桌面资源转换为 ID3D11Texture2D 失败：{0}")]
    ResourceCast(#[source] WinError),

    /// 释放帧失败。
    #[error("释放桌面帧失败：{0}")]
    Release(#[source] WinError),

    /// 上一帧还没释放就再次抓帧，DXGI 不允许这种调用顺序。
    #[error("上一帧尚未释放，必须先调用 release()")]
    FrameStillHeld,

    /// 输出尺寸为 0，后续按此尺寸分配纹理会失败。
    #[error("显示输出尺寸非法：{width}x{height}")]
    InvalidDimensions {
        /// 检测到的宽度，单位像素。
        width: u32,
        /// 检测到的高度，单位像素。
        height: u32,
    },
}

impl DxgiCaptureError {
    /// 是否由 GPU 设备丢失/驱动重置引起。
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::DeviceLost(error)
            | Self::Acquire(error)
            | Self::ResourceCast(error)
            | Self::Release(error)
            | Self::DuplicationCreation(error)
            | Self::DeviceCreation(error) => is_device_lost_error(error),
            _ => false,
        }
    }
}

/// 单个显示器在 Windows 虚拟桌面坐标系中的矩形区域（单位像素）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    /// 左边界 X 坐标（副屏在主屏左侧时可为负数）。
    pub left: i32,
    /// 上边界 Y 坐标（副屏在主屏上方时可为负数）。
    pub top: i32,
    /// 右边界 X 坐标（不含）。
    pub right: i32,
    /// 下边界 Y 坐标（不含）。
    pub bottom: i32,
}

impl MonitorRect {
    /// 转为四元组 `(left, top, right, bottom)`，供输入坐标映射使用。
    pub fn as_tuple(self) -> (i32, i32, i32, i32) {
        (self.left, self.top, self.right, self.bottom)
    }
}

/// Windows 桌面采集器（支持主屏及多显示器切换）。
///
/// 单个实例对应一个桌面复制会话。DXGI 全系统最多允许 4 个并发会话，
/// 因此全进程只应创建一个实例并复用。
pub struct DxgiCapture {
    /// D3D11 设备。S5 的视频处理器必须与本采集器使用同一个设备，否则纹理无法共享。
    device: ID3D11Device,
    /// 设备上下文。GPU 侧命令（如 VideoProcessorBlt）通过它提交。
    context: ID3D11DeviceContext,
    /// 桌面复制接口，负责取帧与释放帧。
    ///
    /// 用 Option 是为了重绑时能先彻底释放旧会话：AMD 驱动对同一输出
    /// 只允许存在一个复制会话，旧对象不释放就建新的会返回 E_INVALIDARG
    /// （实测 0x80070057），表现为重绑永远失败。
    duplication: Option<IDXGIOutputDuplication>,
    /// 采集宽度，构造时从复制描述里读出，单位像素。
    width: u32,
    /// 采集高度，构造时从复制描述里读出，单位像素。
    height: u32,
    /// 当前采集的显示器下标（0 恒为主屏，1..N 为副屏）。
    monitor_index: usize,
    /// 本机检测到的可用显示器总数（至少为 1）。
    monitor_count: usize,
    /// 当前显示器在虚拟桌面坐标系中的边界矩形。
    desktop_rect: MonitorRect,
    /// 当前是否持有一帧未释放。
    frame_held: bool,
    /// 是否已经成功抓到过至少一帧有效桌面画面。
    ///
    /// 首次抓帧即使遇到 `LastPresentTime == 0` 也要放行，确保静止桌面能立即出首帧；
    /// 一旦已有首帧，后续纯鼠标移动更新（无桌面像素变更）直接跳过以省下 GPU 编码开销。
    has_captured_image: bool,
    /// 显示器方向。非 0° 时画面方向需要上层处理，当前版本只记录不旋转。
    rotation: DXGI_MODE_ROTATION,
}

impl DxgiCapture {
    /// 创建主屏（显示器 0）采集器。
    ///
    /// 选屏规则：遍历所有适配器的所有输出，取桌面坐标覆盖 (0,0) 的那个（Windows 的主显示器）；
    /// 若都不覆盖原点，退化为第一个可用输出。
    pub fn new() -> Result<Self, DxgiCaptureError> {
        Self::new_for_monitor(0)
    }

    /// 创建指定显示器下标的采集器（0=主屏，1..N=副屏；越界自动回退主屏）。
    pub fn new_for_monitor(monitor_index: usize) -> Result<Self, DxgiCaptureError> {
        // SAFETY: 以下调用只使用本函数内创建的 COM 对象，参数均为栈上有效指针；
        // 返回的接口在 self 生命周期内保持存活。
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(DxgiCaptureError::FactoryCreation)?;
            let (adapter, output, desktop_rect, actual_index, monitor_count) =
                select_output_by_index(&factory, monitor_index)?;

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL_11_0;
            // 传了显式适配器时驱动类型必须是 UNKNOWN（DXGI 的硬性约定）。
            // BGRA_SUPPORT 必须带：否则后续视频处理器不接受桌面纹理的 BGRA 输入。
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&FEATURE_LEVELS),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
            .map_err(DxgiCaptureError::DeviceCreation)?;

            let device = device.ok_or(DxgiCaptureError::Incomplete("ID3D11Device"))?;
            let context = context.ok_or(DxgiCaptureError::Incomplete("ID3D11DeviceContext"))?;

            // 硬件 H.264 编码器通过 DXGI 设备管理器直接读显存，要求设备在创建时
            // 带 VIDEO_SUPPORT；同时编码工作会发生在 MF 的线程里，必须打开
            // 多线程保护，否则驱动侧访问同一设备可能未定义。
            match device.cast::<ID3D10Multithread>() {
                Ok(multithread) => {
                    // 本函数整体已在 unsafe 块内；返回值只表示此前的保护状态，
                    // 我们只关心「设置成功」，无需读取。
                    let _ = multithread.SetMultithreadProtected(true);
                }
                Err(error) => tracing::debug!(%error, "设备不支持 ID3D10Multithread，跳过线程保护"),
            }
            // 复制会话的创建逻辑与重绑共用，避免两条路径行为漂移。
            let duplication = create_duplication(&device, &output)?;
            // 复制描述里的模式尺寸就是桌面像素尺寸，S5 按它预分配 NV12 纹理。
            let desc = duplication.GetDesc();
            let width = desc.ModeDesc.Width;
            let height = desc.ModeDesc.Height;
            if width == 0 || height == 0 {
                return Err(DxgiCaptureError::InvalidDimensions { width, height });
            }
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                // 旋转屏的画面方向由上层决定，这里只提示，不静默给出歪的画面。
                tracing::warn!(
                    rotation = desc.Rotation.0,
                    "显示器处于旋转状态，当前版本未做旋转处理"
                );
            }

            tracing::info!(
                width,
                height,
                monitor_index = actual_index,
                monitor_count,
                feature_level = format_args!("0x{:X}", level.0),
                "DXGI 显示器采集已就绪"
            );

            Ok(Self {
                device,
                context,
                duplication: Some(duplication),
                width,
                height,
                monitor_index: actual_index,
                monitor_count,
                desktop_rect,
                frame_held: false,
                has_captured_image: false,
                rotation: desc.Rotation,
            })
        }
    }

    /// 在现有 D3D11 设备上重新绑定桌面复制会话。
    ///
    /// 锁屏、UAC、改分辨率会让旧 `IDXGIOutputDuplication` 失效，但 D3D11
    /// 设备本身通常仍然有效。这里只替换复制接口，不创建新设备、不重建
    /// 视频处理器和编码器；只有分辨率或旋转真的变化时，返回 `true`
    /// 让上层重建依赖尺寸的 NV12 转换器和编码器。
    ///
    /// 返回 `Ok(false)` 表示设备与尺寸都可继续复用。
    pub fn rebind(&mut self) -> Result<bool, DxgiCaptureError> {
        // 旧会话已经失效，ReleaseFrame 大概率也失败；这里只尽力归还，
        // 失败不能阻塞重绑，否则锁屏后会永远卡在旧会话上。
        if self.frame_held {
            self.frame_held = false;
            // SAFETY: 只在会话仍存在时调用；返回值只用于排障。
            if let Some(duplication) = self.duplication.as_ref()
                && let Err(error) = unsafe { duplication.ReleaseFrame() }
            {
                tracing::debug!(
                    hr = format_args!("0x{:08X}", error.code().0 as u32),
                    "失效会话释放旧帧失败，继续重绑"
                );
            }
        }

        // 先彻底释放旧会话再建新的：AMD 驱动对同一输出只允许一个复制
        // 会话，旧对象即使已经失效也占着那个位置，不先释放会返回
        // E_INVALIDARG（0x80070057），表现为重绑永远失败。
        self.duplication = None;

        // SAFETY: 工厂只用于枚举输出，返回的接口在函数结束前保持有效。
        let factory: IDXGIFactory1 =
            unsafe { CreateDXGIFactory1().map_err(DxgiCaptureError::FactoryCreation)? };
        let (_adapter, output, desktop_rect, actual_index, monitor_count) =
            select_output_by_index(&factory, self.monitor_index)?;
        let duplication = create_duplication(&self.device, &output)?;

        // SAFETY: duplication 刚创建且有效，GetDesc 只写入栈上结构体。
        let desc = unsafe { duplication.GetDesc() };
        let width = desc.ModeDesc.Width;
        let height = desc.ModeDesc.Height;
        if width == 0 || height == 0 {
            return Err(DxgiCaptureError::InvalidDimensions { width, height });
        }
        let geometry_changed =
            width != self.width || height != self.height || desc.Rotation != self.rotation;

        self.duplication = Some(duplication);
        self.width = width;
        self.height = height;
        self.monitor_index = actual_index;
        self.monitor_count = monitor_count;
        self.desktop_rect = desktop_rect;
        self.has_captured_image = false;
        self.rotation = desc.Rotation;

        tracing::info!(
            width,
            height,
            rotation = desc.Rotation.0,
            geometry_changed,
            "桌面复制会话已重新绑定（复用 D3D11 设备）"
        );
        Ok(geometry_changed)
    }

    /// 抓一帧。
    ///
    /// 返回值区分三种情况：新帧 / 无变化 / 会话失效。只有真正的错误才走 `Err`。
    /// 默认等待 [`DXGI_ACQUIRE_TIMEOUT_MS`] 毫秒，桌面静止时最多阻塞这么久。
    pub fn acquire(&mut self) -> Result<CaptureOutcome, DxgiCaptureError> {
        self.acquire_with_timeout(DXGI_ACQUIRE_TIMEOUT_MS)
    }

    /// 带自定义等待时长的抓帧。
    ///
    /// 等待时长决定实时性：传 0 只取已就绪的帧；传一个帧间隔（30 fps 约
    /// 33 ms）则阻塞到新画面或超时，采集本身成为推流节拍源。停流与背压
    /// 响应要求调用方把等待夹在百毫秒以内。首次抓帧仍建议用默认的 100ms，
    /// 避免忙等。
    pub fn acquire_with_timeout(
        &mut self,
        timeout_ms: u32,
    ) -> Result<CaptureOutcome, DxgiCaptureError> {
        if self.frame_held {
            return Err(DxgiCaptureError::FrameStillHeld);
        }
        // 重绑失败期间会话为空，按可重建状态上报，由调用方退避后重试。
        let duplication = self.duplication.as_ref().ok_or(DxgiCaptureError::SessionUnavailable)?;

        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: info / resource 都是栈上变量，指针在调用期间有效；
        // duplication 来自 new()，未被释放。
        let acquired =
            unsafe { duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };

        if let Err(error) = acquired {
            let code = error.code();
            if code == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(CaptureOutcome::NoChange);
            }
            if is_device_lost_error(&error) {
                tracing::warn!(
                    hr = format_args!("0x{:08X}", code.0 as u32),
                    "检测到 GPU 设备丢失或暂停，需要重建整条图形管线"
                );
                return Err(DxgiCaptureError::DeviceLost(error));
            }
            if code == DXGI_ERROR_ACCESS_LOST || code == DXGI_ERROR_SESSION_DISCONNECTED {
                // 锁屏、改分辨率、UAC、远程会话切换都会走到这里，属于可恢复状态。
                tracing::info!(
                    hr = format_args!("0x{:08X}", code.0 as u32),
                    "桌面复制会话失效，需要重建"
                );
                return Ok(CaptureOutcome::AccessLost);
            }
            return Err(DxgiCaptureError::Acquire(error));
        }

        // 已有首帧后，过滤纯光标更新（LastPresentTime == 0 且 AccumulatedFrames == 0）：
        // 此时桌面像素没有任何变化，立刻归还帧并返回 NoChange，省去无意义的 GPU 转换与编码。
        if self.has_captured_image && info.LastPresentTime == 0 && info.AccumulatedFrames == 0 {
            // SAFETY: AcquireNextFrame 已成功，必须立即配对调用 ReleaseFrame 归还桌面帧。
            let _ = unsafe { duplication.ReleaseFrame() };
            return Ok(CaptureOutcome::NoChange);
        }

        let resource = match resource {
            Some(resource) => resource,
            None => {
                // 已经拿到了帧却没给资源，必须补一次 ReleaseFrame，否则会话卡死。
                let _ = unsafe { duplication.ReleaseFrame() };
                return Err(DxgiCaptureError::Incomplete("IDXGIResource"));
            }
        };

        // SAFETY: resource 是刚拿到的桌面资源，cast 只做 QueryInterface。
        let texture: ID3D11Texture2D = match resource.cast() {
            Ok(texture) => texture,
            Err(error) => {
                // 转换失败同样要先释放，避免桌面被永久锁住。
                let _ = unsafe { duplication.ReleaseFrame() };
                return Err(DxgiCaptureError::ResourceCast(error));
            }
        };

        let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: 纹理刚创建且有效，指针指向栈上结构体。
        unsafe { texture.GetDesc(&mut texture_desc) };

        self.frame_held = true;
        self.has_captured_image = true;
        Ok(CaptureOutcome::Frame(CapturedFrame {
            texture,
            width: texture_desc.Width,
            height: texture_desc.Height,
            accumulated_frames: info.AccumulatedFrames,
            protected_content_masked_out: info.ProtectedContentMaskedOut.as_bool(),
        }))
    }

    /// 释放当前帧。抓下一帧前必须调用。
    ///
    /// 重复调用是安全的：没有待释放帧时直接返回 `Ok`。
    pub fn release(&mut self) -> Result<(), DxgiCaptureError> {
        if !self.frame_held {
            return Ok(());
        }
        // 先清标记再释放：即使 ReleaseFrame 失败（例如会话已经断开），
        // 也不要把对象永久卡在「持有帧」状态。
        self.frame_held = false;
        let duplication = self.duplication.as_ref().ok_or(DxgiCaptureError::SessionUnavailable)?;
        // SAFETY: duplication 有效，且当前确实持有一帧。
        unsafe { duplication.ReleaseFrame() }.map_err(DxgiCaptureError::Release)
    }

    /// D3D11 设备。S5 创建视频处理器时必须复用这个设备。
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// D3D11 设备上下文，用于提交 GPU 侧命令。
    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    /// 采集宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 采集高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 当前是否还有未释放的帧。
    pub fn frame_held(&self) -> bool {
        self.frame_held
    }

    /// 显示器旋转方向。不等于 `DXGI_MODE_ROTATION_IDENTITY` 时画面方向需要上层处理。
    pub fn rotation(&self) -> DXGI_MODE_ROTATION {
        self.rotation
    }

    /// 当前采集的显示器下标（0=主屏，1..N=副屏）。
    pub fn monitor_index(&self) -> usize {
        self.monitor_index
    }

    /// 当前检测到的可用显示器总数。
    pub fn monitor_count(&self) -> usize {
        self.monitor_count
    }

    /// 当前显示器在虚拟桌面坐标系中的矩形区域。
    pub fn desktop_rect(&self) -> MonitorRect {
        self.desktop_rect
    }
}

impl Drop for DxgiCapture {
    fn drop(&mut self) {
        // 退出时若还持有帧，尽量归还，避免桌面复制会话残留锁定。
        if self.frame_held {
            // SAFETY: duplication 在 Drop 时仍然有效。
            if let Some(duplication) = self.duplication.as_ref()
                && let Err(error) = unsafe { duplication.ReleaseFrame() }
            {
                tracing::warn!(
                    hr = format_args!("0x{:08X}", error.code().0 as u32),
                    "退出时释放桌面帧失败"
                );
            }
            self.frame_held = false;
        }
    }
}

/// 在当前 D3D11 设备上为指定输出建立桌面复制会话。
///
/// 初始化与「会话失效后重绑」共用本函数，确保两条路径对 `DuplicateOutput1`
/// 的降级规则完全一致。设备由调用方持有，函数本身不创建设备。
fn create_duplication(
    device: &ID3D11Device,
    output: &IDXGIOutput,
) -> Result<IDXGIOutputDuplication, DxgiCaptureError> {
    // SAFETY: device/output 由调用方保证在调用期间有效；返回的复制接口
    // 由调用方持有，直到下一次重绑或对象销毁。
    unsafe {
        // 优先使用 IDXGIOutput5：明确声明只要 BGRA8，避免部分驱动在
        // HDR/广色域桌面上返回无法直接编码的 FP16 纹理。
        if let Ok(output5) = output.cast::<IDXGIOutput5>() {
            match output5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                Ok(duplication) => {
                    tracing::info!("桌面复制使用 DuplicateOutput1（BGRA8）");
                    return Ok(duplication);
                }
                Err(error) => tracing::warn!(
                    hr = format_args!("0x{:08X}", error.code().0 as u32),
                    "DuplicateOutput1 失败，退回老接口"
                ),
            }
        }
        let output1: IDXGIOutput1 = output.cast().map_err(DxgiCaptureError::DuplicationCreation)?;
        output1.DuplicateOutput(device).map_err(DxgiCaptureError::DuplicationCreation)
    }
}
/// 遍历适配器与输出，按「主屏排第 0 位，其余副屏依次排列」返回指定下标的显示输出。
///
/// 选中适配器很重要：D3D11 设备必须建在该适配器上，否则 `DuplicateOutput` 会失败。
/// 请求下标越界时自动回退到索引 0（主屏），避免显示器热拔出导致整条屏幕流中断。
fn select_output_by_index(
    factory: &IDXGIFactory1,
    requested_index: usize,
) -> Result<(IDXGIAdapter1, IDXGIOutput, MonitorRect, usize, usize), DxgiCaptureError> {
    let mut outputs: Vec<(IDXGIAdapter1, IDXGIOutput, MonitorRect, bool)> = Vec::new();

    for adapter_index in 0..MAX_ADAPTERS {
        // SAFETY: factory 有效；索引越界时 DXGI 返回 DXGI_ERROR_NOT_FOUND。
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            // 索引用尽，后面的编号必然也没有。
            Err(_) => break,
        };

        for output_index in 0..MAX_OUTPUTS_PER_ADAPTER {
            // SAFETY: adapter 有效；索引越界时返回 DXGI_ERROR_NOT_FOUND。
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(_) => break,
            };

            let Some((rect, is_primary)) = inspect_output_rect(&output) else {
                continue;
            };
            outputs.push((adapter.clone(), output, rect, is_primary));
        }
    }

    if outputs.is_empty() {
        return Err(DxgiCaptureError::NoOutput);
    }

    // 把主屏固定换到第 0 位，保证 index=0 永远对应主显示器，兼容旧协议。
    if let Some(primary_pos) = outputs.iter().position(|entry| entry.3)
        && primary_pos != 0
    {
        let primary = outputs.remove(primary_pos);
        outputs.insert(0, primary);
    }

    let total_count = outputs.len();
    let actual_index = if requested_index < total_count {
        requested_index
    } else {
        tracing::warn!(
            requested_index,
            total_count,
            "请求的显示器下标超出当前屏幕数，自动回退主屏（0）"
        );
        0
    };
    let (adapter, output, rect, _) = outputs.swap_remove(actual_index);
    tracing::info!(
        monitor_index = actual_index,
        monitor_count = total_count,
        left = rect.left,
        top = rect.top,
        right = rect.right,
        bottom = rect.bottom,
        "已选中 DXGI 显示器输出"
    );
    Ok((adapter, output, rect, actual_index, total_count))
}

/// 读取输出的桌面矩形区域并判定是否为主显示器（覆盖桌面原点 `(0,0)`）。
fn inspect_output_rect(output: &IDXGIOutput) -> Option<(MonitorRect, bool)> {
    // SAFETY: output 有效，GetDesc 只写栈上结构体。
    let desc = unsafe { output.GetDesc() }.ok()?;
    let rect = desc.DesktopCoordinates;
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    let is_primary = rect.left <= PRIMARY_ORIGIN
        && rect.top <= PRIMARY_ORIGIN
        && rect.right > PRIMARY_ORIGIN
        && rect.bottom > PRIMARY_ORIGIN;
    Some((
        MonitorRect { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom },
        is_primary,
    ))
}
