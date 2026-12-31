//! 2610 剪切板 handler：Windows `OpenClipboard` / `GetClipboardData` /
//! `SetClipboardData` 封装。
//!
//! 线上格式见 `common/src/clipboard/codec.rs`，全部大端：
//!
//! ```text
//! 请求 : [op u8][len u32 BE][utf8 text]
//! 响应: [status u8][len u32 BE][utf8 text]
//! ```
//!
//! v1 只做纯文本 `Get` / `Set`，单次 ≤256 KiB。成功与失败都回一条
//! `CommandClipboard`（2610）回包，让操作员在「屏幕」面板里直接看到
//! 读到的文本或失败原因；解码失败才退回 `BeaconOutput` 错误包。
//!
//! 注意：回包命令号必须是 2610 —— 用 [`Response::new`] 而不是
//! `error_output_response`，后者打的是 `BeaconOutput`（命令号 1000），
//! core 的 2610 回执解析器不会认。

use red_cell_common::clipboard;
use red_cell_common::demon::DemonCommand;
use tracing::{debug, warn};

use super::DispatchResult;
use super::chunk_bof::run_once;
use super::{Response, error_output_response};

/// 2610 剪贴板 BOF 的 COFF 目标文件，编译自 `bofs/clipboard/clipboard.c`。
///
/// 仅测试构建直接读取 `.o` 校验 COFF 头；生产构建从 master 下发的资产缓存取。
#[cfg(test)]
static CLIPBOARD_BOF_OBJECT: std::sync::LazyLock<Vec<u8>> =
    std::sync::LazyLock::new(|| include_bytes!("../../bofs/clipboard/clipboard.o").to_vec());

/// 屏幕 UDP/KCP 实时剪切板通道直通入口：跳过 BOF 加载直接执行原生 Win32 剪切板操作，
/// 返回编码后的 2610 响应字节以立刻经 KCP 回传 core。
pub(crate) fn apply_raw_clipboard_request(payload: &[u8]) -> Option<Vec<u8>> {
    let request = match clipboard::decode_request(payload) {
        Ok(request) => request,
        Err(error) => {
            warn!(%error, "KCP 实时 2610 剪切板请求解码失败");
            return None;
        }
    };
    let response = imp::apply(&request);
    match clipboard::encode_response(&response) {
        Ok(encoded) => Some(encoded),
        Err(error) => {
            warn!(%error, "KCP 实时 2610 剪切板回执编码失败");
            None
        }
    }
}

/// 处理一条 `CommandClipboard`（2610）任务。
///
/// 解码失败说明服务端和 agent 的协议版本不一致，走 `BeaconOutput` 错误包；
/// 平台调用失败则按协议回 `status=Failed`，文本字段携带中文原因。
///
/// 优先走 BOF（`bofs/clipboard/clipboard.c`）：Win32 剪切板调用和响应编码放进
/// 可替换的 `.o`，结果经 `SlEmitChunk` 以 2610 为分片种类回传，core 侧重组后
/// 直接进 2610 的解码器。请求解码失败仍在 BOF 之前拦截；加载器不可用、BOF
/// 异常或零分片时回落下面的原生实现，行为不变。
pub(super) fn handle_clipboard(payload: &[u8], request_id: u32) -> DispatchResult {
    let request = match clipboard::decode_request(payload) {
        Ok(request) => request,
        Err(error) => {
            warn!(%error, "CommandClipboard: 请求解码失败");
            return error_output_response(&format!("CommandClipboard: {error}"));
        }
    };

    debug!(
        op = ?request.op,
        text_bytes = request.text.len(),
        "CommandClipboard: 收到剪切板请求"
    );

    // 请求已解码通过，可以安全地把原始字节交给内联载荷：入参格式就是
    // 2610 请求本身。失败直接报错，不再回落原生实现。
    #[cfg(windows)]
    {
        run_clipboard_bof(payload, request_id)
    }

    #[cfg(not(windows))]
    {
        let _ = request_id;
        let response = imp::apply(&request);

        let encoded = match clipboard::encode_response(&response) {
            Ok(encoded) => encoded,
            Err(error) => {
                // 响应正文已经过本端校验，正常不会失败；真失败说明平台返回了
                // 超过 256 KiB 的文本，按协议错误上报，不静默截断。
                warn!(%error, "CommandClipboard: 回执编码失败");
                return error_output_response(&format!("CommandClipboard: {error}"));
            }
        };

        debug!(
            status = ?response.status,
            text_bytes = response.text.len(),
            "CommandClipboard: 回执已编码"
        );

        DispatchResult::Respond(Response::new(DemonCommand::CommandClipboard, encoded))
    }
}

// ─── BOF 执行 ────────────────────────────────────────────────────────────────

/// 用 BOF 跑一次剪切板操作。
///
/// 失败（加载器缺失、符号没解析、异常、零分片）直接返回错误，不再回落原生实现。
#[cfg(windows)]
fn run_clipboard_bof(payload: &[u8], request_id: u32) -> DispatchResult {
    let object = match super::asset::object("clipboard") {
        Ok(object) => object,
        Err(message) => {
            warn!(%message, "Clipboard: BOF asset unavailable");
            return error_output_response(&format!("Clipboard: BOF asset unavailable: {message}"));
        }
    };
    match run_once(&object, payload, request_id) {
        Ok(chunks) => DispatchResult::MultiRespond(
            chunks
                .into_iter()
                .map(|chunk| Response::new(DemonCommand::CommandInlineExecute, chunk))
                .collect(),
        ),
        Err(message) => {
            warn!(%message, "CommandClipboard: 内联执行失败");
            error_output_response(&format!("CommandClipboard: 内联执行失败：{message}"))
        }
    }
}

// ─── Windows 实现 ────────────────────────────────────────────────────────────

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::ptr;

    use red_cell_common::clipboard::{
        CLIPBOARD_MAX_BYTES, ClipboardOp, ClipboardRequest, ClipboardResponse,
    };
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::GMEM_MOVEABLE;
    use windows::Win32::System::Ole::CF_UNICODETEXT;

    /// Win32 剪切板格式号：`CF_UNICODETEXT` 是 `CLIPBOARD_FORMAT(u16)`，
    /// 而 `GetClipboardData` / `SetClipboardData` 接收 `u32`，这里统一转换。
    const UNICODE_TEXT_FORMAT: u32 = CF_UNICODETEXT.0 as u32;

    /// UTF-16 码元字节数：用于把字符数换算成 `GlobalAlloc` 需要的字节数。
    const UTF16_CODE_UNIT_BYTES: usize = 2;

    /// 读取时允许扫描的最大 UTF-16 码元数。
    ///
    /// 取 `CLIPBOARD_MAX_BYTES / 2 + 1`：即便全是 ASCII，也正好覆盖 256 KiB
    /// 的 UTF-8 上限；多出的 1 个码元用于容纳结尾 NUL。超出即判定异常，
    /// 避免坏数据导致无限扫描。
    const MAX_SCAN_CODE_UNITS: usize = CLIPBOARD_MAX_BYTES / UTF16_CODE_UNIT_BYTES + 1;

    /// 打开剪切板的 RAII 守卫：无论成功失败，离开作用域都会 `CloseClipboard`。
    struct ClipboardGuard {
        /// 是否真的打开成功；失败时 `CloseClipboard` 不应再调用。
        opened: bool,
    }

    impl ClipboardGuard {
        /// 打开剪切板；`None` 表示当前任务拥有者。
        fn open() -> Result<Self, String> {
            // SAFETY: `OpenClipboard` 只接收一个可空 HWND；传 None 表示
            // 关联到当前任务。调用不涉及任何 Rust 借用的内存。
            match unsafe { OpenClipboard(None) } {
                Ok(()) => Ok(Self { opened: true }),
                Err(error) => Err(format!("打开剪切板失败: {error}")),
            }
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            if self.opened {
                // SAFETY: 只有 `open()` 成功时才置 `opened = true`，
                // 与 `OpenClipboard` 严格配对；忽略关闭错误。
                let _ = unsafe { CloseClipboard() };
            }
        }
    }

    /// 执行一次剪切板操作，把平台错误翻译成协议状态。
    pub(super) fn apply(request: &ClipboardRequest) -> ClipboardResponse {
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

        // SAFETY: `GetClipboardData` 只读系统剪切板；传入合法格式号。
        // 未持有句柄时返回错误，这里按「空文本」处理（剪切板里没有文本）。
        let handle = match unsafe { GetClipboardData(UNICODE_TEXT_FORMAT) } {
            Ok(handle) => handle,
            Err(_) => return ClipboardResponse::ok(String::new()),
        };

        // HANDLE 与 HGLOBAL 都是 `*mut c_void` 的薄包装，语义上可互转。
        let global = HGLOBAL(handle.0);

        // SAFETY: `GlobalLock` 接收 `GetClipboardData` 返回的有效句柄；
        // 返回裸指针，空指针表示锁定失败。
        let pointer = unsafe { crate::dynapi::global_lock(global.0) };
        if pointer.is_null() {
            return ClipboardResponse::failed("锁定剪切板内存失败");
        }

        let units = pointer.cast::<u16>();
        let mut length = 0usize;
        while length < MAX_SCAN_CODE_UNITS {
            // SAFETY: `GlobalLock` 返回的是系统分配的 UTF-16 缓冲区，
            // 以 NUL 结尾；最多扫描 `MAX_SCAN_CODE_UNITS` 个码元，
            // 保证不会越过理论最大长度。
            let unit = unsafe { ptr::read_unaligned(units.add(length)) };
            if unit == 0 {
                break;
            }
            length += 1;
        }

        // SAFETY: `global` 来自 `GetClipboardData`，必须与 `GlobalLock` 配对。
        let _ = unsafe { crate::dynapi::global_unlock(global.0) };

        if length == MAX_SCAN_CODE_UNITS {
            return ClipboardResponse::too_large();
        }

        // SAFETY: 上面的循环已经确认 `[0, length)` 都是有效码元，
        // 且 `length` 不超过 `MAX_SCAN_CODE_UNITS`。
        let slice = unsafe { std::slice::from_raw_parts(units, length) };
        let text = String::from_utf16_lossy(slice);

        if text.len() > CLIPBOARD_MAX_BYTES {
            return ClipboardResponse::too_large();
        }

        ClipboardResponse::ok(text)
    }

    /// 把纯文本写入剪切板。
    fn write_text(text: &str) -> ClipboardResponse {
        if text.len() > CLIPBOARD_MAX_BYTES {
            return ClipboardResponse::too_large();
        }

        // Win32 的 CF_UNICODETEXT 要求以 NUL 结尾的 UTF-16 缓冲区；
        // 字节数 = (码元数 + 1) * 2。
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let byte_len = utf16.len() * UTF16_CODE_UNIT_BYTES;

        let _guard = match ClipboardGuard::open() {
            Ok(guard) => guard,
            Err(message) => return ClipboardResponse::failed(message),
        };

        // SAFETY: `EmptyClipboard` 要求调用方已打开剪切板；
        // `_guard` 保证这一点。
        if let Err(error) = unsafe { EmptyClipboard() } {
            return ClipboardResponse::failed(format!("清空剪切板失败: {error}"));
        }

        // SAFETY: `GlobalAlloc` 只分配系统堆内存，返回句柄或空指针。
        let global_pointer = unsafe { crate::dynapi::global_alloc(GMEM_MOVEABLE.0, byte_len) };
        if global_pointer.is_null() {
            return ClipboardResponse::failed("分配剪切板内存失败".to_string());
        }
        let global = HGLOBAL(global_pointer);

        // SAFETY: `global` 是刚分配的可移动内存句柄。
        let pointer = unsafe { crate::dynapi::global_lock(global.0) };
        if pointer.is_null() {
            // SAFETY: 分配成功但锁定失败，句柄仍归本进程所有，必须释放。
            let _ = unsafe { GlobalFree(Some(global)) };
            return ClipboardResponse::failed("锁定剪切板内存失败");
        }

        // SAFETY: 目标缓冲区由 `GlobalAlloc` 分配了 `byte_len` 字节，
        // 源切片长度正好 `byte_len`，两块内存不重叠。
        unsafe {
            ptr::copy_nonoverlapping(utf16.as_ptr().cast::<u8>(), pointer.cast::<u8>(), byte_len);
        }

        // SAFETY: 与上面的 `GlobalLock` 配对；解锁失败不影响后续
        // `SetClipboardData`，系统仍会接管整块内存。
        let _ = unsafe { crate::dynapi::global_unlock(global.0) };

        // SAFETY: `SetClipboardData` 成功后内存所有权移交系统，不能再释放；
        // 失败时句柄仍归本进程，下面显式 `GlobalFree`。
        match unsafe { SetClipboardData(UNICODE_TEXT_FORMAT, Some(HANDLE(global.0))) } {
            Ok(_) => ClipboardResponse::ok(String::new()),
            Err(error) => {
                // SAFETY: `SetClipboardData` 失败，系统未接管 `global`。
                let _ = unsafe { GlobalFree(Some(global)) };
                ClipboardResponse::failed(format!("写入剪切板失败: {error}"))
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 纯文本往返：写入后立刻读回，验证 UTF-16 编码与 NUL 结尾正确。
        ///
        /// 该用例会真实覆盖运行测试机器的剪切板内容，默认忽略；需要现场
        /// 验证时手工执行 `cargo test -p specter --lib -- --ignored`。
        #[test]
        #[ignore = "会改写本机剪切板，默认只在手工验收时运行"]
        fn set_then_get_roundtrip() {
            let text = "剪切板 roundtrip ✅";
            let write = write_text(text);
            assert_eq!(write.status, red_cell_common::clipboard::ClipboardStatus::Ok);
            let read = read_text();
            assert_eq!(read.status, red_cell_common::clipboard::ClipboardStatus::Ok);
            assert_eq!(read.text, text);
        }

        /// 超限文本在写入前就被拒绝，不触碰系统剪切板。
        #[test]
        fn write_rejects_oversized_text() {
            let text = "a".repeat(CLIPBOARD_MAX_BYTES + 1);
            let response = write_text(&text);
            assert_eq!(response.status, red_cell_common::clipboard::ClipboardStatus::TooLarge);
        }
    }
}

// ─── 非 Windows 构建 ─────────────────────────────────────────────────────────

#[cfg(not(windows))]
mod imp {
    use red_cell_common::clipboard::{ClipboardRequest, ClipboardResponse};

    /// 非 Windows 构建不支持 Win32 剪切板 API，直接回平台不支持。
    pub(super) fn apply(_request: &ClipboardRequest) -> ClipboardResponse {
        ClipboardResponse::unsupported_platform()
    }
}

#[cfg(test)]
mod tests {
    use red_cell_common::demon::DemonCommand;

    use super::*;

    /// 坏请求必须走 `BeaconOutput` 错误包，而不是 2610 回包。
    #[test]
    fn malformed_request_returns_beacon_error() {
        match handle_clipboard(&[0x00, 0x00], 1) {
            DispatchResult::Respond(response) => {
                assert_eq!(response.command_id, u32::from(DemonCommand::BeaconOutput));
            }
            other => panic!("期望 BeaconOutput 回包，实际 {other:?}"),
        }
    }
}

// ─── BOF 结构测试 ─────────────────────────────────────────────────────────────

#[cfg(all(test, windows))]
mod bof_tests {
    use super::CLIPBOARD_BOF_OBJECT;

    /// COFF 头：机种必须是 x86-64（0x8664），节数不能为 0。
    ///
    /// 防的是误提交 ELF / PE 可执行文件或空文件；重新生成请用
    /// `bofs/build-bof.ps1`。
    #[test]
    fn clipboard_bof_is_x64_coff() {
        assert!(CLIPBOARD_BOF_OBJECT.len() > 20, "BOF 目标文件过短");
        let machine = u16::from_le_bytes([CLIPBOARD_BOF_OBJECT[0], CLIPBOARD_BOF_OBJECT[1]]);
        let sections = u16::from_le_bytes([CLIPBOARD_BOF_OBJECT[2], CLIPBOARD_BOF_OBJECT[3]]);
        assert_eq!(machine, 0x8664, "BOF 必须是 x86-64 COFF");
        assert!(sections > 0, "BOF 至少要有一个节");
    }
}
