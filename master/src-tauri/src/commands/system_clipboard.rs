//! 系统剪贴板读写命令（纯文本 + Windows `CF_HDROP` 文件列表）。
//!
//! 为什么需要这层：RDP 画面是一块 canvas，浏览器原生的 `copy` / `paste` 事件
//! 不会在 canvas 上产生文本或文件，`navigator.clipboard` 在 Tauri WebView 里又受
//! 手势、权限与格式限制。前端需要把远端文本/文件真正写进操作系统剪贴板，本地
//! 粘贴也要先读到系统剪贴板里的文本或文件列表再推给远端，所以统一交给 Rust 侧
//! `arboard`（文本）与 `clipboard-win`（Windows `CF_HDROP` 文件列表，100% safe API）。
//!
//! 所有调用都放到阻塞线程，避免 `OpenClipboard` 被占用时卡住 Tauri 的异步运行时。

use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use serde::Serialize;
use tracing::{info, warn};

/// 打开剪贴板失败时的重试次数。
///
/// Windows 上别的进程（输入法、截图工具）会短暂独占剪贴板，`OpenClipboard`
/// 返回 ERROR_ACCESS_DENIED 是常态；重试几次就能拿到。
const CLIPBOARD_RETRY_ATTEMPTS: u32 = 3;

/// `clipboard-win` 单轮打开系统剪贴板的内部尝试次数。
#[cfg(windows)]
const CLIPBOARD_OPEN_ATTEMPTS: usize = 10;

/// Windows Shell 用于指示拖放/粘贴动作（复制或移动）的注册剪贴板格式名。
#[cfg(windows)]
const PREFERRED_DROP_EFFECT_FORMAT: &str = "Preferred DropEffect";

/// Windows Shell `DROPEFFECT_COPY` 常量（Win32 `oleidl.h`）：粘贴时按复制语义处理。
#[cfg(windows)]
const DROPEFFECT_COPY: u32 = 1;

/// 每次重试前的等待时间（毫秒）。
const CLIPBOARD_RETRY_DELAY_MS: u64 = 30;

/// 单次系统剪贴板文本读写的字节上限（4 MiB）。
const MAX_CLIPBOARD_BYTES: usize = 4 * 1024 * 1024;

/// 单次系统剪贴板文件列表路径条数上限。
const MAX_CLIPBOARD_FILES: usize = 4_096;

/// 读取操作系统剪贴板后的统一载荷：优先识别文件列表（`CF_HDROP`），其次纯文本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SystemClipboardContent {
    /// 剪贴板为空或不含受支持的文本/文件格式。
    Empty,
    /// 纯文本内容。
    Text {
        /// UTF-8 文本原文。
        text: String,
    },
    /// 文件/目录绝对路径列表（Windows Explorer 复制产生）。
    Files {
        /// 绝对路径列表。
        paths: Vec<String>,
    },
}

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

/// 校验待写入剪贴板的文件路径列表非空、未超数量上限且路径均存在。
fn validate_clipboard_files(paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("INVALID_ARGS: 文件路径列表为空".to_owned());
    }
    if paths.len() > MAX_CLIPBOARD_FILES {
        return Err(format!(
            "CLIPBOARD_TOO_LARGE: 文件数量 {} 超过上限 {}",
            paths.len(),
            MAX_CLIPBOARD_FILES
        ));
    }
    for path in paths {
        if path.trim().is_empty() || !Path::new(path).exists() {
            return Err(format!("NOT_FOUND: 剪贴板文件路径不存在: {path}"));
        }
    }
    Ok(())
}

/// 统一读取系统剪贴板（优先文件列表 `CF_HDROP`，其次纯文本）。
#[tauri::command]
pub async fn system_clipboard_read() -> Result<SystemClipboardContent, String> {
    let result = tauri::async_runtime::spawn_blocking(read_content_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_READ_FAILED: 读取剪贴板任务失败: {error}"))?;
    match &result {
        Ok(SystemClipboardContent::Files { paths }) => {
            info!(count = paths.len(), "系统剪贴板读取完成（文件列表）");
        }
        Ok(SystemClipboardContent::Text { text }) => {
            info!(chars = text.chars().count(), "系统剪贴板读取完成（文本）");
        }
        Ok(SystemClipboardContent::Empty) => {}
        Err(error) => warn!(%error, "系统剪贴板读取失败"),
    }
    result
}

/// 读系统剪贴板纯文本（兼容既有调用点）。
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

/// 写系统剪贴板文件列表（Windows `CF_HDROP`），写入后用户可直接在资源管理器按 Ctrl+V 粘贴。
#[tauri::command]
pub async fn system_clipboard_write_files(paths: Vec<String>) -> Result<(), String> {
    validate_clipboard_files(&paths)?;
    let count = paths.len();
    info!(count, "收到系统剪贴板文件写入请求");
    let result =
        tauri::async_runtime::spawn_blocking(move || write_files_blocking(&paths))
            .await
            .map_err(|error| format!("CLIPBOARD_WRITE_FAILED: 写入文件剪贴板任务失败: {error}"))?;
    match &result {
        Ok(()) => info!(count, "系统剪贴板文件写入完成"),
        Err(error) => warn!(count, %error, "系统剪贴板文件写入失败"),
    }
    result
}

/// 阻塞版统一读取：Windows 下优先检测 `CF_HDROP`，无文件再回落纯文本。
fn read_content_blocking() -> Result<SystemClipboardContent, String> {
    if let Some(paths) = read_files_blocking()?
        && !paths.is_empty()
    {
        return Ok(SystemClipboardContent::Files { paths });
    }
    let text = read_text_blocking()?;
    if text.is_empty() {
        Ok(SystemClipboardContent::Empty)
    } else {
        Ok(SystemClipboardContent::Text { text })
    }
}

/// Windows 下读取 `CF_HDROP` 文件路径列表；非文件格式返回 `Ok(None)`。
#[cfg(windows)]
fn read_files_blocking() -> Result<Option<Vec<String>>, String> {
    use clipboard_win::{formats, is_format_avail};

    if !is_format_avail(formats::CF_HDROP) {
        return Ok(None);
    }
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        match clipboard_win::get_clipboard::<Vec<String>, _>(formats::FileList) {
            Ok(mut paths) => {
                paths.retain(|p| !p.trim().is_empty());
                if paths.len() > MAX_CLIPBOARD_FILES {
                    paths.truncate(MAX_CLIPBOARD_FILES);
                }
                return Ok((!paths.is_empty()).then_some(paths));
            }
            Err(_) if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS => {
                sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
            }
            // 读取失败（例如剪贴板刚被其它进程覆盖成非文件）时降级走纯文本读取。
            Err(_) => return Ok(None),
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
fn read_files_blocking() -> Result<Option<Vec<String>>, String> {
    Ok(None)
}

/// Windows 下清空旧剪贴板格式并写入 `CF_HDROP` 文件列表与 `Preferred DropEffect=COPY`。
#[cfg(windows)]
fn write_files_blocking(paths: &[String]) -> Result<(), String> {
    let mut last_error = String::new();
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        let result =
            clipboard_win::Clipboard::new_attempts(CLIPBOARD_OPEN_ATTEMPTS).and_then(|_clip| {
                // 必须显式传 `DoClear` 先调 `EmptyClipboard()`：
                // `clipboard_win::raw::set_file_list` 默认用 `NoClear`，会残留上一次资源管理器
                // 复制的 `Shell IDList Array` / `FileNameW` 等格式，导致本地 Ctrl+V 时资源管理器
                // 仍优先粘贴旧文件、完全忽略新写入的 `CF_HDROP`。
                clipboard_win::raw::set_file_list_with(paths, clipboard_win::options::DoClear)?;
                if let Some(drop_effect_fmt) =
                    clipboard_win::raw::register_format(PREFERRED_DROP_EFFECT_FORMAT)
                {
                    let _ = clipboard_win::raw::set_without_clear(
                        drop_effect_fmt.get(),
                        &DROPEFFECT_COPY.to_le_bytes(),
                    );
                }
                Ok(())
            });
        match result {
            Ok(()) => return Ok(()),
            Err(error) => last_error = error.to_string(),
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
        }
    }
    Err(format!("CLIPBOARD_WRITE_FAILED: 写入系统文件剪贴板失败: {last_error}"))
}

#[cfg(not(windows))]
fn write_files_blocking(_paths: &[String]) -> Result<(), String> {
    Err("UNSUPPORTED_PLATFORM: 当前平台暂不支持写入文件剪贴板".to_owned())
}

/// 阻塞版读取纯文本：带有限重试，避开别的进程短暂占用剪贴板。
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

/// 阻塞版写入纯文本：同样重试，写成功后系统剪贴板里就是远端文本。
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

    #[test]
    fn validate_clipboard_files_rejects_empty_and_missing_paths() {
        assert!(validate_clipboard_files(&[]).is_err());
        assert!(validate_clipboard_files(&["Z:\\nonexistent\\file.bin".to_owned()]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn write_files_clears_stale_formats_and_sets_copy_drop_effect() {
        let temp_file =
            std::env::temp_dir().join(format!("smartlink-clip-test-{}.txt", std::process::id()));
        std::fs::write(&temp_file, b"rdp-clip-test").expect("创建测试文件");
        let path_str = temp_file.to_string_lossy().into_owned();

        // 先写入一条纯文本模拟剪贴板里残留的旧格式，确认写入文件列表后会将其彻底清空。
        write_text_blocking("stale-clipboard-text".to_owned()).expect("预置旧文本格式");
        write_files_blocking(std::slice::from_ref(&path_str)).expect("写入文件剪贴板");

        assert!(
            !clipboard_win::is_format_avail(clipboard_win::formats::CF_UNICODETEXT),
            "写入 CF_HDROP 时必须清空旧格式，避免残留 Shell IDList Array / 文本覆盖新文件"
        );
        let read_back = read_files_blocking().expect("读取文件剪贴板").expect("应返回文件列表");
        assert_eq!(read_back, vec![path_str]);

        let drop_effect_fmt = clipboard_win::raw::register_format(PREFERRED_DROP_EFFECT_FORMAT)
            .expect("注册 Preferred DropEffect 格式");
        let _clip = clipboard_win::Clipboard::new_attempts(CLIPBOARD_OPEN_ATTEMPTS)
            .expect("打开剪贴板校验 Preferred DropEffect");
        let mut raw_effect = [0u8; 4];
        let n = clipboard_win::raw::get(drop_effect_fmt.get(), &mut raw_effect)
            .expect("应写入 Preferred DropEffect");
        assert_eq!(n, 4);
        assert_eq!(u32::from_le_bytes(raw_effect), DROPEFFECT_COPY);
        drop(_clip);

        let _ = std::fs::remove_file(&temp_file);
    }
}
