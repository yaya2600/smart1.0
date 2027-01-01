//! Native Windows clipboard implementation for the plugin.
//!
//! 与 agent 内核原先的 `dispatch/clipboard.rs` 语义一致（纯文本 Get/Set、256 KiB
//! 上限、错误文案中文）；改用 `windows-sys` 直接调用 Win32，避免插件再依赖
//! agent 的 dynapi。

use std::ptr;

use red_cell_common::clipboard::{self, ClipboardOp, ClipboardRequest, ClipboardResponse};

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };

    /// `CF_UNICODETEXT`（`Win32::System::Ole::CF_UNICODETEXT` 的数值）。
    const UNICODE_TEXT_FORMAT: u32 = 13;
    /// UTF-16 码元字节数。
    const UTF16_CODE_UNIT_BYTES: usize = 2;
    /// 读取时允许扫描的最大 UTF-16 码元数（含一个结尾 NUL 余量）。
    const MAX_SCAN_CODE_UNITS: usize = clipboard::CLIPBOARD_MAX_BYTES / UTF16_CODE_UNIT_BYTES + 1;

    /// 打开剪切板的 RAII 守卫。
    struct ClipboardGuard {
        /// 是否成功打开；失败时 Drop 不调用 CloseClipboard。
        opened: bool,
    }

    impl ClipboardGuard {
        /// 打开剪切板；`Err` 为中文原因。
        fn open() -> Result<Self, String> {
            // SAFETY: 传空 HWND 表示当前任务；无 Rust 借用参数。
            let ok = unsafe { OpenClipboard(ptr::null_mut()) };
            if ok != 0 {
                Ok(Self { opened: true })
            } else {
                Err(format!("打开剪切板失败: {}", std::io::Error::last_os_error()))
            }
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            if self.opened {
                // SAFETY: 只有 open 成功才置 opened=true，严格配对。
                let _ = unsafe { CloseClipboard() };
            }
        }
    }

    /// 执行一次剪切板操作。
    pub(crate) fn apply(request: &ClipboardRequest) -> ClipboardResponse {
        match request.op {
            ClipboardOp::Get => read_text(),
            ClipboardOp::Set => write_text(&request.text),
        }
    }

    /// 读取当前剪切板的纯文本。
    fn read_text() -> ClipboardResponse {
        let _guard = match ClipboardGuard::open() {
            Ok(guard) => guard,
            Err(message) => return ClipboardResponse::failed(message),
        };

        // SAFETY: 只读取系统剪切板当前文本句柄；格式号合法。
        let handle: HANDLE = unsafe { GetClipboardData(UNICODE_TEXT_FORMAT) };
        if handle.is_null() {
            return ClipboardResponse::ok(String::new());
        }

        // SAFETY: handle 是 GetClipboardData 返回的有效内存句柄。
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            return ClipboardResponse::failed("锁定剪切板内存失败");
        }

        let units = pointer.cast::<u16>();
        let mut length = 0usize;
        while length < MAX_SCAN_CODE_UNITS {
            // SAFETY: 系统分配的 UTF-16 缓冲区以 NUL 结尾；上限扫描防越界。
            let unit = unsafe { ptr::read_unaligned(units.add(length)) };
            if unit == 0 {
                break;
            }
            length += 1;
        }

        // SAFETY: 与上面的 GlobalLock 配对。
        let _ = unsafe { GlobalUnlock(handle) };

        if length == MAX_SCAN_CODE_UNITS {
            return ClipboardResponse::too_large();
        }

        // SAFETY: 循环已确认 [0, length) 为有效码元。
        let slice = unsafe { std::slice::from_raw_parts(units, length) };
        let text = String::from_utf16_lossy(slice);
        if text.len() > clipboard::CLIPBOARD_MAX_BYTES {
            return ClipboardResponse::too_large();
        }
        ClipboardResponse::ok(text)
    }

    /// 把纯文本写入剪切板。
    fn write_text(text: &str) -> ClipboardResponse {
        if text.len() > clipboard::CLIPBOARD_MAX_BYTES {
            return ClipboardResponse::too_large();
        }
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let byte_len = utf16.len() * UTF16_CODE_UNIT_BYTES;

        let _guard = match ClipboardGuard::open() {
            Ok(guard) => guard,
            Err(message) => return ClipboardResponse::failed(message),
        };

        // SAFETY: 已打开剪切板。
        if unsafe { EmptyClipboard() } == 0 {
            return ClipboardResponse::failed(format!(
                "清空剪切板失败: {}",
                std::io::Error::last_os_error()
            ));
        }

        // SAFETY: GlobalAlloc 返回 HGLOBAL；GMEM_MOVEABLE 由 API 要求。
        let global: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
        if global.is_null() {
            return ClipboardResponse::failed("分配剪切板内存失败".to_string());
        }

        // SAFETY: global 是刚分配的可移动内存句柄。
        let pointer = unsafe { GlobalLock(global) };
        if pointer.is_null() {
            // SAFETY: SetClipboardData 尚未接管，必须释放。
            let _ = unsafe { GlobalFree(global) };
            return ClipboardResponse::failed("锁定剪切板内存失败");
        }

        // SAFETY: 目标缓冲区有 byte_len 字节，源切片长度相同且不重叠。
        unsafe {
            ptr::copy_nonoverlapping(utf16.as_ptr().cast::<u8>(), pointer.cast::<u8>(), byte_len);
        }

        // SAFETY: 与 GlobalLock 配对。
        let _ = unsafe { GlobalUnlock(global) };

        // SAFETY: 成功后内存所有权移交系统；失败时仍归本进程，下面释放。
        let stored = unsafe { SetClipboardData(UNICODE_TEXT_FORMAT, global) };
        if stored.is_null() {
            // SAFETY: SetClipboardData 失败，系统未接管 global。
            let _ = unsafe { GlobalFree(global) };
            ClipboardResponse::failed(format!(
                "写入剪切板失败: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            ClipboardResponse::ok(String::new())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    /// 非 Windows 构建不支持 Win32 剪切板 API。
    pub(crate) fn apply(_request: &ClipboardRequest) -> ClipboardResponse {
        ClipboardResponse::unsupported_platform()
    }
}

pub(crate) use imp::apply;

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 超限文本在写入前就被拒绝，不触碰系统剪切板。
    #[test]
    fn write_rejects_oversized_text() {
        let text = "a".repeat(clipboard::CLIPBOARD_MAX_BYTES + 1);
        let response = apply(&ClipboardRequest { op: ClipboardOp::Set, text });
        assert_eq!(response.status, clipboard::ClipboardStatus::TooLarge);
    }

    /// 真实剪贴板往返（默认忽略：会改写本机剪贴板）。
    #[test]
    #[ignore = "会改写本机剪贴板，默认只在手工验收时运行"]
    fn set_then_get_roundtrip() {
        let text = "specter clipboard plugin roundtrip ✅";
        let write = apply(&ClipboardRequest::set(text));
        assert_eq!(write.status, clipboard::ClipboardStatus::Ok);
        let read = apply(&ClipboardRequest::get());
        assert_eq!(read.status, clipboard::ClipboardStatus::Ok);
        assert_eq!(read.text, text);
    }
}
