//! 系统剪贴板读写命令。
//!
//! 为什么需要这层：RDP 画面是一块 canvas，浏览器原生的 `copy` / `paste` 事件
//! 不会在 canvas 上产生文本，`navigator.clipboard` 在 Tauri WebView 里又受
//! 手势与权限限制。前端拿到远端文本后要真正写进操作系统剪贴板，本地 Ctrl+V
//! 也要先读到系统剪贴板再推给远端，所以把这件事交给 Rust 侧 `arboard`。
//!
//! 约束：只处理纯文本；图片/文件剪贴板不在本层范围。所有调用都放到阻塞线程，
//! 避免 `OpenClipboard` 被占用时卡住 Tauri 的异步运行时。

use std::thread::sleep;
use std::time::Duration;

use tracing::{info, warn};

/// 打开剪贴板失败时的重试次数。
///
/// Windows 上别的进程（输入法、截图工具）会短暂独占剪贴板，`OpenClipboard`
/// 返回 ERROR_ACCESS_DENIED 是常态；重试几次就能拿到。
const CLIPBOARD_RETRY_ATTEMPTS: u32 = 3;

/// 每次重试前的等待时间（毫秒）。
const CLIPBOARD_RETRY_DELAY_MS: u64 = 30;

/// 单次系统剪贴板文本读写的字节上限（4 MiB）。
///
/// 防止几十 MB 的剪贴板内容在进入前端 `MAX_CLIPBOARD_CHARS` 检查之前就经 Tauri IPC
/// 整块序列化撑爆内存。
const MAX_CLIPBOARD_BYTES: usize = 4 * 1024 * 1024;

/// 校验剪贴板文本字节数不超过 [`MAX_CLIPBOARD_BYTES`]。
fn validate_clipboard_size(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err(format!(
            "CLIPBOARD_TOO_LARGE: 剪贴板文本 {} 字节超过上限 {} 字节",
            text.len(),
            MAX_CLIPBOARD_BYTES
        ));
    }
    Ok(())
}

/// 读系统剪贴板纯文本。
///
/// 剪贴板里没有文本（例如只有图片）时返回空串，不算错误：前端按「没有可粘贴
/// 内容」处理即可。
#[tauri::command]
pub async fn system_clipboard_read_text() -> Result<String, String> {
    let result = tauri::async_runtime::spawn_blocking(read_text_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_READ_FAILED: 读取剪贴板任务失败: {error}"))?;
    match &result {
        Ok(text) => info!(chars = text.chars().count(), "系统剪贴板读取完成"),
        Err(error) => warn!(%error, "系统剪贴板读取失败"),
    }
    result
}

/// 写系统剪贴板纯文本。
#[tauri::command]
pub async fn system_clipboard_write_text(text: String) -> Result<(), String> {
    validate_clipboard_size(&text)?;
    // 先记入口：前端到底有没有把远端文本交过来，只能靠这条日志区分。
    let chars = text.chars().count();
    info!(chars, "收到系统剪贴板写入请求");
    let result = tauri::async_runtime::spawn_blocking(move || write_text_blocking(text))
        .await
        .map_err(|error| format!("CLIPBOARD_WRITE_FAILED: 写入剪贴板任务失败: {error}"))?;
    match &result {
        Ok(()) => info!(chars, "系统剪贴板写入完成"),
        Err(error) => warn!(chars, %error, "系统剪贴板写入失败"),
    }
    result
}

/// 阻塞版读取：带有限重试，避开别的进程短暂占用剪贴板。
fn read_text_blocking() -> Result<String, String> {
    let mut last_error = String::new();
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        match arboard::Clipboard::new() {
            Ok(mut clipboard) => match clipboard.get_text() {
                Ok(text) => {
                    validate_clipboard_size(&text)?;
                    return Ok(text);
                }
                Err(arboard::Error::ContentNotAvailable) => return Ok(String::new()),
                Err(error) => last_error = error.to_string(),
            },
            Err(error) => last_error = error.to_string(),
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
        }
    }
    Err(format!("CLIPBOARD_READ_FAILED: 读取系统剪贴板失败: {last_error}"))
}

/// 阻塞版写入：同样重试，写成功后系统剪贴板里就是远端文本。
fn write_text_blocking(text: String) -> Result<(), String> {
    let mut last_error = String::new();
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        match arboard::Clipboard::new() {
            Ok(mut clipboard) => match clipboard.set_text(text.as_str()) {
                Ok(()) => return Ok(()),
                Err(error) => last_error = error.to_string(),
            },
            Err(error) => last_error = error.to_string(),
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
        }
    }
    Err(format!("CLIPBOARD_WRITE_FAILED: 写入系统剪贴板失败: {last_error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_clipboard_size_enforces_upper_bound() {
        assert!(validate_clipboard_size("").is_ok());
        assert!(validate_clipboard_size("hello").is_ok());
        assert!(validate_clipboard_size(&"a".repeat(MAX_CLIPBOARD_BYTES)).is_ok());

        let err = validate_clipboard_size(&"a".repeat(MAX_CLIPBOARD_BYTES + 1))
            .expect_err("超过上限的剪贴板文本必须被拒收");
        assert!(err.starts_with("CLIPBOARD_TOO_LARGE:"));
    }
}
