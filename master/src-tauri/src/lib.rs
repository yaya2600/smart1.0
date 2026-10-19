//! 主进程运行时：组装 Tauri Builder（窗口/命令/插件）。
//!
//! M0 阶段只有窗口三键（前端经 @tauri-apps/api/window 调用）；
//! M2 起新增 `api` 模块，提供 teamserver REST 代理命令与连接配置托管。
mod api;

/// 启动 Tauri 运行时并进入事件循环，由 main.rs 调用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(api::ConnectionState::default())
        .invoke_handler(tauri::generate_handler![
            api::save_connection,
            api::get_connection,
            api::api_get,
            api::api_request,
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 运行时启动失败");
}
