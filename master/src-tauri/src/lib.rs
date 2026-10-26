//! 主进程运行时：组装 Tauri Builder（窗口/命令/插件）。
//!
//! M0 阶段只有窗口三键（前端经 @tauri-apps/api/window 调用）；
//! M2 起新增 `api` 模块，提供 teamserver REST 代理命令与连接配置托管。
//!
//! 窗口为什么用代码创建而不写在 `tauri.conf.json` 的 `app.windows`：
//! 自动化端到端验证需要给 WebView2 注入 `--remote-debugging-port`，
//! 而该参数只能经 `WebviewWindowBuilder::additional_browser_args` 传入
//! （`tauri.conf.json` 没有对应字段），由 config 自动创建的窗口拿不到它。
mod ai_approvals;
mod ai_calls;
mod api;
mod local_fs;
mod logging;
mod screen_ws;
// 公开给 examples/ 里的联调探针复用，避免探针另写一份（可能退化的）TLS 配置。
pub mod tls;

/// 环境变量名：自定义 WebView2 附加浏览器参数。
///
/// 设置了就用设置值（trim 后非空），供本地联调临时改调试端口之类的场景使用。
const ENV_WEBVIEW2_EXTRA_ARGS: &str = "SMARTLINK_WEBVIEW_EXTRA_ARGS";

/// WebView2 调试端口：仅 debug 构建注入，release 包不带调试入口。
///
/// 自动化端到端验证脚本据此通过 Chrome DevTools Protocol 连上**真实 webview**，
/// 做真实点击与输入，而不是只在 Rust 层模拟请求。
const DEBUG_PORT: u16 = 9333;

/// wry 0.55.1 自带的默认附加参数，见其 `src/webview2/mod.rs:297`。
///
/// 一旦自行调用 `additional_browser_args`，默认值会被**整体覆盖**，
/// 因此必须把这三项一起带上，否则 WebView2 会恢复右键迷你菜单与
/// SmartScreen 弹窗。
const WEBVIEW2_DEFAULT_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";

/// 主窗口标签：前端 `getCurrentWindow()` 与窗口三键命令都按这个标签找窗口。
const MAIN_WINDOW_LABEL: &str = "main";

/// 拼出本次启动要用的 WebView2 附加参数；不需要注入时返回 None。
///
/// 优先级：环境变量 > debug 构建默认调试端口 > 不注入。
fn webview2_extra_args() -> Option<String> {
    if let Ok(custom) = std::env::var(ENV_WEBVIEW2_EXTRA_ARGS) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if cfg!(debug_assertions) {
        // 调试端口固定值而非魔数：端口冲突时改这里或改用环境变量覆盖。
        return Some(format!("{WEBVIEW2_DEFAULT_ARGS} --remote-debugging-port={DEBUG_PORT}"));
    }
    None
}

/// 创建主窗口。
///
/// 尺寸与行为必须与 `tauri.conf.json` 里原先的窗口定义保持一致：
/// 1440x900、最小 1080x700、居中、无边框（`decorations: false`）。
/// 标题由前端 Titlebar 绘制，因此这里给个占位标题即可。
fn build_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<()> {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    let mut builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title("Smart C2 · 会话总览")
            .inner_size(1440.0, 900.0)
            .min_inner_size(1080.0, 700.0)
            .center()
            .decorations(false);

    if let Some(extra_args) = webview2_extra_args() {
        builder = builder.additional_browser_args(&extra_args);
    }

    builder.build()?;
    Ok(())
}

/// 启动 Tauri 运行时并进入事件循环，由 main.rs 调用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 日志先于 Tauri 初始化：窗口创建失败也要能在 logs/ 里留下原因。
    logging::init();

    tauri::Builder::default()
        .manage(api::ConnectionState::default())
        .invoke_handler(tauri::generate_handler![
            api::save_connection,
            api::get_connection,
            api::probe_connection,
        api::fetch_server_fingerprint,
            api::api_get,
            api::api_get_base64,
            api::api_request,
            api::api_download,
            api::save_build_script,
            api::api_download_to,
            api::api_download_stream,
            screen_ws::screen_ws_open,
            local_fs::local_list,
            local_fs::local_read_base64,
            local_fs::local_file_stat,
            local_fs::local_read_chunk,
            local_fs::local_write_base64,
            ai_approvals::ai_approvals_list,
            ai_approvals::ai_approvals_show,
            ai_approvals::ai_approvals_approve,
            ai_approvals::ai_approvals_deny,
            ai_calls::ai_calls_list,
            ai_calls::ai_result_read,
            ai_calls::ai_config,
        ])
        .setup(|app| {
            // 窗口在此创建：走到这里时 Runtime 已就绪，可以安全建窗口。
            build_main_window(app.handle())?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Tauri 运行时启动失败");
}
