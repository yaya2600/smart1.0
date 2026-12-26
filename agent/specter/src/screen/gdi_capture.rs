//! GDI 主屏采集兜底（参考 ryl `agent/src/screenshot/ScreenGrabber.cpp` 的 BitBlt 路径）。
//!
//! 触发条件：`DxgiCapture::new()` 失败。典型现场是虚拟机 / 服务器只装了
//! “Microsoft Basic Display Adapter”，`D3D11CreateDevice` 直接返回
//! `DXGI_ERROR_UNSUPPORTED (0x887A0004)`，整条 DXGI 链路不可用。
//!
//! 与 DXGI 路径的差别：
//! - 走 GDI：`GetDC(NULL)` → `BitBlt(SRCCOPY)` 直接写进位图节；
//! - 位图是 `CreateDIBSection` 创建的 **32bpp BGRA、top-down**（负高度）位图节，
//!   像素内存本来就属于调用方，因此**不需要** `GetDIBits` 再回读一遍；
//! - 每帧只有一次 BitBlt，不做任何格式转换或 PNG 编码（那是截图命令的事）。
//!
//! 为什么不用 `CreateCompatibleBitmap`：那样拿到的是设备相关位图（DDB），
//! 抓完还得调 `GetDIBits` 转成 DIB 才能读像素。位图节省掉了这次回读，
//! 但虚拟机实测 **BitBlt 本身仍要约 160 ms**（DWM 软件合成是主要成本），
//! 所以 GDI 只作为最后兜底；实时桌面优先走 WGC（见 `wgc_capture.rs`）。
//!
//! 只采主屏：主屏原点恒为 (0,0)，尺寸取 `GetSystemMetrics(SM_CXSCREEN/SM_CYSCREEN)`。
//! NV12 要求宽高为偶数，这里向下取整到偶数；最多各丢 1 个像素。
#![allow(unsafe_code)]

use std::ffi::c_void;

use windows::Win32::Foundation::GetLastError;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// 每像素字节数：32bpp BGRA。
const BYTES_PER_PIXEL: usize = 4;

/// 主屏最小可用边长，单位像素。
///
/// NV12 的色度平面按 2×2 采样，宽高必须 ≥ 2 且为偶数；小于这个值没有可编码的画面。
const MIN_CAPTURE_EDGE: u32 = 2;

/// `SelectObject` 失败时返回的哨兵句柄 `(HGDIOBJ)-1`。
///
/// windows crate 未导出 `HGDI_ERROR` 常量；选择非区域 GDI 对象失败时返回该值，
/// NULL 只在区域对象场景出现。两者都必须判为失败，否则会把 -1 当成上一个
/// GDI 对象保存，导致位图未真正选入 DC 或旧位图无法删除而泄漏。
const HGDI_ERROR_HANDLE: isize = -1;

/// 判断 `SelectObject` 是否失败（NULL 或 `HGDI_ERROR`）。
fn select_object_failed(handle: HGDIOBJ) -> bool {
    handle.0.is_null() || handle.0 as isize == HGDI_ERROR_HANDLE
}

/// GDI 采集错误。
#[derive(Debug, thiserror::Error)]
pub enum GdiCaptureError {
    /// 主屏尺寸非法：无头会话、会话 0 或显示服务异常。
    #[error("GDI 主屏尺寸非法：{width}x{height}")]
    InvalidDimensions {
        /// `GetSystemMetrics(SM_CXSCREEN)` 返回值。
        width: i32,
        /// `GetSystemMetrics(SM_CYSCREEN)` 返回值。
        height: i32,
    },

    /// 创建 GDI 对象失败。
    #[error("GDI {stage} 失败（Win32 错误 {code}）")]
    ObjectCreation {
        /// 失败的阶段名，例如 `GetDC` / `CreateCompatibleDC`。
        stage: &'static str,
        /// `GetLastError()` 返回的 Win32 错误码。
        code: u32,
    },

    /// `BitBlt` 抓屏失败。
    #[error("GDI BitBlt 抓屏失败（HRESULT 0x{code:08X}）")]
    BitBlt {
        /// 失败时返回的 HRESULT / Win32 错误码。
        code: u32,
    },
}

/// 一帧 GDI 画面：CPU 内存里的 BGRA 像素 + 尺寸。
///
/// 切片借用采集器的内部缓冲区，下一次 `capture()` 会覆盖它；
/// 调用方必须在同一轮里把数据拷走或上传到 GPU。
pub struct GdiFrame<'a> {
    /// BGRA、top-down、紧密排列的像素。
    pixels: &'a [u8],
    /// 帧宽度，单位像素。
    width: u32,
    /// 帧高度，单位像素。
    height: u32,
}

impl GdiFrame<'_> {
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

/// GDI 主屏采集器。
///
/// 兼容 DC 与位图节在构造时创建并复用，避免每帧反复分配 GDI 对象。
/// 分辨率变化时在下一帧自动重建位图节。
pub struct GdiCapture {
    /// 采集宽度，单位像素，已向下取整到偶数。
    width: u32,
    /// 采集高度，单位像素，已向下取整到偶数。
    height: u32,
    /// 位图节（DIB section）的像素内存，长度 = width × height × 4。
    ///
    /// 这块内存由 `bitmap` 拥有：`BitBlt` 直接把屏幕内容写进来，
    /// 不需要再调一次 `GetDIBits` 把兼容位图转成 DIB。
    /// 指针在 `bitmap` 被删除后立刻失效，因此 Drop 里必须先删位图再置空。
    bits: *mut c_void,
    /// 与屏幕兼容的内存 DC。
    mem_dc: HDC,
    /// 选入内存 DC 的 DIB 位图（位图节）。
    bitmap: HBITMAP,
    /// 内存 DC 创建时的原始位图；销毁前用它恢复，避免删除 GDI 库存对象。
    original_bitmap: HGDIOBJ,
    /// 创建位图节时使用的格式描述：32bpp、BI_RGB、负高度（top-down）。
    bitmap_info: BITMAPINFO,
}

impl GdiCapture {
    /// 创建主屏 GDI 采集器。
    pub fn new() -> Result<Self, GdiCaptureError> {
        let (width, height) = primary_screen_size()?;
        // SAFETY: 以下 GDI 调用只使用本函数创建的句柄；失败路径逐个释放。
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.0.is_null() {
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "GetDC",
                    code: GetLastError().0,
                });
            }

            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.0.is_null() {
                ReleaseDC(None, screen_dc);
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "CreateCompatibleDC",
                    code: GetLastError().0,
                });
            }

            let bitmap_info = make_bitmap_info(width, height);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(screen_dc), &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0);
            let bitmap = match bitmap {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return Err(GdiCaptureError::ObjectCreation {
                        stage: "CreateDIBSection",
                        code: error.code().0 as u32,
                    });
                }
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "CreateDIBSection(ppvBits)",
                    code: GetLastError().0,
                });
            }

            let original_bitmap = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
            ReleaseDC(None, screen_dc);
            if select_object_failed(original_bitmap) {
                // 选入失败时位图仍归本函数所有，必须自己删掉，不能泄漏 GDI 对象。
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem_dc);
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "SelectObject",
                    code: GetLastError().0,
                });
            }

            Ok(Self { width, height, bits, mem_dc, bitmap, original_bitmap, bitmap_info })
        }
    }

    /// 抓一帧主屏，返回 BGRA、top-down、紧密排列的像素。
    ///
    /// 像素直接落在位图节的内存里：`BitBlt` 之后无需任何回读或格式转换。
    pub fn capture(&mut self) -> Result<GdiFrame<'_>, GdiCaptureError> {
        self.ensure_geometry()?;

        // SAFETY: mem_dc / bitmap 在本对象生命周期内有效；bits 指向位图节内存，
        // 长度由创建时的宽高决定，BitBlt 不会越界写。
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.0.is_null() {
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "GetDC",
                    code: GetLastError().0,
                });
            }

            // 只用 SRCCOPY，不带 CAPTUREBLT：CAPTUREBLT 会把分层窗口一起合成，
            // 在虚拟机上额外增加 DWM 合成开销。实测两者都受 BitBlt 主成本限制，
            // 这里选择更轻的 SRCCOPY；极少数纯分层悬浮层可能抓不到，
            // 实时桌面优先保帧率。
            let blt = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                Some(screen_dc),
                0,
                0,
                SRCCOPY,
            );
            ReleaseDC(None, screen_dc);
            if let Err(error) = blt {
                return Err(GdiCaptureError::BitBlt { code: error.code().0 as u32 });
            }

            let length = pixel_buffer_len(self.width, self.height);
            // SAFETY: bits 非空且由位图节保证至少 length 字节；切片只在上层
            // 这一轮内使用，下一次 capture() 会覆盖同一块内存。
            let pixels = std::slice::from_raw_parts(self.bits as *const u8, length);
            Ok(GdiFrame { pixels, width: self.width, height: self.height })
        }
    }

    /// 采集宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 采集高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 检查主屏尺寸并同步内部位图；返回是否发生尺寸变化。
    ///
    /// `capture()` 内部也会做同样的检查；这里单独暴露是为了让调用方
    /// 在抓帧前先判断要不要重建 CPU 转换器和编码器。
    pub fn sync_geometry(&mut self) -> Result<bool, GdiCaptureError> {
        let previous = (self.width, self.height);
        self.ensure_geometry()?;
        Ok(previous != (self.width, self.height))
    }

    /// 分辨率变化后重建位图；尺寸没变时直接返回。
    fn ensure_geometry(&mut self) -> Result<(), GdiCaptureError> {
        let (width, height) = primary_screen_size()?;
        if width == self.width && height == self.height {
            return Ok(());
        }

        // SAFETY: 新位图创建成功后才会替换旧位图；失败时旧位图保持选中，对象仍然可用。
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.0.is_null() {
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "GetDC",
                    code: GetLastError().0,
                });
            }
            let bitmap_info = make_bitmap_info(width, height);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(screen_dc), &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0);
            let bitmap = match bitmap {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    ReleaseDC(None, screen_dc);
                    return Err(GdiCaptureError::ObjectCreation {
                        stage: "CreateDIBSection",
                        code: error.code().0 as u32,
                    });
                }
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                ReleaseDC(None, screen_dc);
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "CreateDIBSection(ppvBits)",
                    code: GetLastError().0,
                });
            }
            let selected = SelectObject(self.mem_dc, HGDIOBJ(bitmap.0));
            ReleaseDC(None, screen_dc);
            if select_object_failed(selected) {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                return Err(GdiCaptureError::ObjectCreation {
                    stage: "SelectObject",
                    code: GetLastError().0,
                });
            }

            // 新位图已经选入 DC，旧位图可以安全删除。
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
            self.bitmap = bitmap;
            self.bits = bits;
            self.bitmap_info = bitmap_info;
        }

        self.width = width;
        self.height = height;
        tracing::info!(width, height, "GDI 采集分辨率变化，已重建 DIB 位图节");
        Ok(())
    }
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        // SAFETY: 只在句柄有效时释放；先恢复原始位图再删除自建位图。
        unsafe {
            if !self.mem_dc.0.is_null() {
                if !self.original_bitmap.0.is_null() {
                    let _ = SelectObject(self.mem_dc, self.original_bitmap);
                }
                if !self.bitmap.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// 读取主屏尺寸并向下取整到偶数（NV12 要求）。
fn primary_screen_size() -> Result<(u32, u32), GdiCaptureError> {
    // SAFETY: GetSystemMetrics 只读取系统指标，没有指针参数。
    let raw_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let raw_height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if raw_width <= 0 || raw_height <= 0 {
        return Err(GdiCaptureError::InvalidDimensions { width: raw_width, height: raw_height });
    }

    let width = (raw_width as u32) & !1;
    let height = (raw_height as u32) & !1;
    if width < MIN_CAPTURE_EDGE || height < MIN_CAPTURE_EDGE {
        return Err(GdiCaptureError::InvalidDimensions { width: raw_width, height: raw_height });
    }
    Ok((width, height))
}

/// 一帧 BGRA 的字节数。
fn pixel_buffer_len(width: u32, height: u32) -> usize {
    width as usize * height as usize * BYTES_PER_PIXEL
}

/// 构造 top-down 32bpp 的 DIB 描述。
fn make_bitmap_info(width: u32, height: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // 负高度 = top-down，扫描行顺序与后续 CPU 转换一致，无需再翻转。
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: pixel_buffer_len(width, height) as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 位图描述必须是 top-down、32bpp、BI_RGB，宽高与请求一致。
    #[test]
    fn bitmap_info_is_top_down_bgra() {
        let info = make_bitmap_info(1280, 800);
        assert_eq!(info.bmiHeader.biWidth, 1280);
        assert_eq!(info.bmiHeader.biHeight, -800);
        assert_eq!(info.bmiHeader.biBitCount, 32);
        assert_eq!(info.bmiHeader.biCompression, BI_RGB.0);
        assert_eq!(info.bmiHeader.biSizeImage, 1280 * 800 * 4);
    }

    /// 像素缓冲区长度按 4 字节/像素计算。
    #[test]
    fn pixel_buffer_len_matches_bgra() {
        assert_eq!(pixel_buffer_len(2, 2), 16);
        assert_eq!(pixel_buffer_len(1280, 800), 1280 * 800 * 4);
    }

    /// `SelectObject` 的失败哨兵（NULL 与 HGDI_ERROR）都必须识别为失败。
    #[test]
    fn select_object_failure_detects_null_and_hgdi_error() {
        assert!(select_object_failed(HGDIOBJ(std::ptr::null_mut())));
        assert!(select_object_failed(HGDIOBJ(HGDI_ERROR_HANDLE as *mut c_void)));
        assert!(!select_object_failed(HGDIOBJ(1 as *mut c_void)));
    }
}
