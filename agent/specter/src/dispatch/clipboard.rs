//! 2610 剪切板命令 handler：Windows 上把请求交给 BOF `clipboard.o`（master 资产）。
//!
//! KCP 实时 2610 通道（屏幕流期间的低延迟路径）已迁到独立插件 `clip-rt`
//! （`plugins/clipboard-plugin`）：agent 内不再保留原生 Win32 剪贴板实现。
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

/// 处理一条 `CommandClipboard`（2610）任务。
///
/// 解码失败说明服务端和 agent 的协议版本不一致，走 `BeaconOutput` 错误包；
/// 平台调用失败则按协议回 `status=Failed`，文本字段携带中文原因。
///
/// 优先走 BOF（`bofs/clipboard/clipboard.c`）：Win32 剪切板调用和响应编码放进
/// 可替换的 `.o`，结果经 `SlEmitChunk` 以 2610 为分片种类回传，core 侧重组后
/// 直接进 2610 的解码器。请求解码失败仍在 BOF 之前拦截；加载器不可用、BOF
/// 异常或零分片时回落下面的原生实现，行为不变。
pub(super) fn handle_clipboard(
    payload: &[u8],
    request_id: u32,
    memory_alloc: u32,
) -> DispatchResult {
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
        run_clipboard_bof(payload, request_id, memory_alloc)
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
fn run_clipboard_bof(payload: &[u8], request_id: u32, memory_alloc: u32) -> DispatchResult {
    let object = match super::asset::object("clipboard") {
        Ok(object) => object,
        Err(message) => {
            warn!(%message, "Clipboard: BOF asset unavailable");
            return error_output_response(&format!("Clipboard: BOF asset unavailable: {message}"));
        }
    };
    match run_once(&object, payload, request_id, memory_alloc) {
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
        match handle_clipboard(&[0x00, 0x00], 1, 0) {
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
