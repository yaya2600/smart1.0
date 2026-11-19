//! `CommandClipboard`（ID 2610）：Linux 剪切板读取 / 写入。
//!
//! 载荷由 `common::clipboard` 严格解析（大端 `[tag u8][len u32 BE][utf8]`），
//! 纯文本 `Get` / `Set`，单次 ≤256 KiB。结果按 2610 回执回给服务端，
//! 用 `PendingCallback::Structured` 而不是 `Error`，这样前端「屏幕」面板
//! 能直接显示读到的文本；只有解码失败才回 `Error`，避免协议不一致时
//! 静默丢请求。
//!
//! # 平台限制
//!
//! 只走 X11（`XConvertSelection` / `XSetSelectionOwner`）。Wayland 原生会话
//! 没有 `DISPLAY` 或 `XOpenDisplay` 失败时回 `UnsupportedPlatform`，与
//! `screenshot.rs` / `input.rs` 的平台边界一致。
//!
//! # 写入的生命周期
//!
//! X11 剪切板内容归「选区所有者窗口」所有：窗口一销毁，内容就没了。因此
//! `Set` 完成后会起一个后台线程继续应答 `SelectionRequest`，最长保持
//! [`x11::SET_HOLD_SECONDS`] 秒。多数桌面剪贴板管理器会在这段时间内抓走
//! 内容并接管，所以实际操作可用；超过窗口期仍未被抓取的内容会丢失，
//! 该限制已在 `docs/SCREEN-STREAM-PROTOCOL.md` 的 2610 章节写明。

use red_cell_common::clipboard;
use red_cell_common::demon::DemonCommand;

use crate::error::PhantomError;

use super::PhantomState;
use super::types::PendingCallback;

mod x11;

/// 处理 `CommandClipboard`（ID 2610）。
///
/// 所有失败都转成 callback 返回，函数本身保持 `Ok(())`，避免单次剪切板
/// 操作失败被上层当成致命错误中断任务循环。
pub(super) async fn execute_clipboard(
    payload: &[u8],
    request_id: u32,
    state: &mut PhantomState,
) -> Result<(), PhantomError> {
    let request = match clipboard::decode_request(payload) {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(request_id, %error, "剪切板请求解码失败");
            state.queue_callback(PendingCallback::Error {
                request_id,
                text: format!("剪切板请求解码失败: {error}"),
            });
            return Ok(());
        }
    };

    // X11 调用是同步 FFI，放进阻塞线程避免卡住 Tokio 调度器。
    let response = tokio::task::spawn_blocking(move || x11::apply(&request)).await;

    let response = match response {
        Ok(response) => response,
        Err(join_error) => {
            tracing::warn!(request_id, %join_error, "剪切板工作线程异常退出");
            state.queue_callback(PendingCallback::Error {
                request_id,
                text: format!("剪切板线程异常: {join_error}"),
            });
            return Ok(());
        }
    };

    let encoded = match clipboard::encode_response(&response) {
        Ok(encoded) => encoded,
        Err(error) => {
            tracing::warn!(request_id, %error, "剪切板回执编码失败");
            state.queue_callback(PendingCallback::Error {
                request_id,
                text: format!("剪切板回执编码失败: {error}"),
            });
            return Ok(());
        }
    };

    tracing::debug!(
        request_id,
        status = response.status.to_u8(),
        text_bytes = response.text.len(),
        "剪切板请求已完成"
    );

    state.queue_callback(PendingCallback::Structured {
        command_id: u32::from(DemonCommand::CommandClipboard),
        request_id,
        payload: encoded,
    });

    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::clipboard::{
        ClipboardRequest, ClipboardStatus, decode_response, encode_request,
    };

    /// 测试期间清空 `DISPLAY`，保证走「平台不支持」分支。
    ///
    /// 持有 `DISPLAY_LOCK` 避免与截图 / 输入测试互相干扰；析构时恢复原值。
    struct NoDisplay {
        _lock: std::sync::MutexGuard<'static, ()>,
        saved: Option<std::ffi::OsString>,
    }

    impl NoDisplay {
        fn new() -> Self {
            let lock = crate::command::tests::DISPLAY_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let saved = std::env::var_os("DISPLAY");
            // SAFETY: 本测试持有 DISPLAY_LOCK，其他测试不会同时读写该变量。
            unsafe { std::env::remove_var("DISPLAY") };
            Self { _lock: lock, saved }
        }
    }

    impl Drop for NoDisplay {
        fn drop(&mut self) {
            // SAFETY: DISPLAY_LOCK 仍由本结构体持有，直到 drop 结束。
            unsafe {
                match self.saved.take() {
                    Some(value) => std::env::set_var("DISPLAY", value),
                    None => std::env::remove_var("DISPLAY"),
                }
            }
        }
    }

    /// 执行一次 2610 请求并取回产生的回调。
    async fn run(payload: Vec<u8>, request_id: u32) -> Vec<PendingCallback> {
        let mut state = PhantomState::default();
        execute_clipboard(&payload, request_id, &mut state)
            .await
            .expect("execute_clipboard 不应返回致命错误");
        state.drain_callbacks()
    }

    #[tokio::test]
    async fn malformed_payload_reports_error() {
        let callbacks = run(vec![0xFF], 9).await;
        let [PendingCallback::Error { request_id, text }] = callbacks.as_slice() else {
            panic!("期望单个 Error 回调，实际: {callbacks:?}");
        };
        assert_eq!(*request_id, 9);
        assert!(text.contains("解码失败"), "错误文案应说明解码失败: {text}");
    }

    #[tokio::test]
    async fn get_with_trailing_bytes_reports_error() {
        let mut payload = encode_request(&ClipboardRequest::get()).expect("编码 Get 请求");
        payload.push(b'x');
        let callbacks = run(payload, 10).await;
        let [PendingCallback::Error { request_id, .. }] = callbacks.as_slice() else {
            panic!("多余字节应被拒绝，实际: {callbacks:?}");
        };
        assert_eq!(*request_id, 10);
    }

    #[tokio::test]
    async fn get_without_display_reports_unsupported_platform() {
        let _guard = NoDisplay::new();
        let payload = encode_request(&ClipboardRequest::get()).expect("编码 Get 请求");
        let callbacks = run(payload, 11).await;
        let [PendingCallback::Structured { command_id, request_id, payload }] =
            callbacks.as_slice()
        else {
            panic!("期望 Structured 回调，实际: {callbacks:?}");
        };
        assert_eq!(*command_id, u32::from(DemonCommand::CommandClipboard));
        assert_eq!(*request_id, 11);
        let response = decode_response(payload).expect("解码响应");
        assert_eq!(response.status, ClipboardStatus::UnsupportedPlatform);
        assert!(response.text.is_empty());
    }

    #[tokio::test]
    async fn set_without_display_reports_unsupported_platform() {
        let _guard = NoDisplay::new();
        let payload =
            encode_request(&ClipboardRequest::set("smoke".to_owned())).expect("编码 Set 请求");
        let callbacks = run(payload, 12).await;
        let [PendingCallback::Structured { command_id, request_id, payload }] =
            callbacks.as_slice()
        else {
            panic!("期望 Structured 回调，实际: {callbacks:?}");
        };
        assert_eq!(*command_id, u32::from(DemonCommand::CommandClipboard));
        assert_eq!(*request_id, 12);
        let response = decode_response(payload).expect("解码响应");
        assert_eq!(response.status, ClipboardStatus::UnsupportedPlatform);
    }

    /// 真实 X11 往返：`Set` 写入后立刻 `Get`，应读回同一段文本。
    ///
    /// 只有在设置了 `DISPLAY` 且能连上 X 服务器时才真正执行；无桌面会话的
    /// 机器（例如纯 CI 容器）会直接跳过并打印一行说明，不把环境缺失算成失败。
    /// 触发方式：`Xvfb :99 & DISPLAY=:99 cargo test -p phantom --lib -- --test-threads=1`。
    #[tokio::test]
    async fn set_then_get_round_trip_on_x11() {
        if std::env::var_os("DISPLAY").is_none() {
            eprintln!("跳过 X11 剪切板往返测试：未设置 DISPLAY");
            return;
        }

        // 与「无 DISPLAY」用例互斥：同一进程里不能一边删 DISPLAY 一边读写。
        let _lock = crate::command::tests::DISPLAY_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let text = "smartlink 剪切板往返 <>&\"' 换行\n第二行";
        let set = super::x11::apply(&ClipboardRequest::set(text.to_owned()));
        assert_eq!(set.status, ClipboardStatus::Ok, "Set 失败: {:?}", set.text);

        let got = super::x11::apply(&ClipboardRequest::get());
        assert_eq!(got.status, ClipboardStatus::Ok, "Get 失败: {:?}", got.text);
        assert_eq!(got.text, text);
    }
}
