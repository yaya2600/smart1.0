//! 主进程运行时：组装 Tauri Builder（窗口/命令/插件）。
//! M0 阶段无自定义命令；窗口三键由前端经 @tauri-apps/api/window 调用。

/// 启动 Tauri 运行时并进入事件循环，由 main.rs 调用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default().run(tauri::generate_context!()).expect("Tauri 运行时启动失败");
}
