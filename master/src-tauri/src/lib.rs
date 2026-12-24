//! 主进程运行时：装配单进程 `Core`、创建 Tauri 窗口并进入事件循环。
//!
//! v2 只有一份状态：`smartlink_app::Core`。启动时按内置配置完成全部业务装配
//! （数据库、agent 注册表、listener、AI、屏幕 UDP 中继与日志），再把 `Arc<Core>`
//! 交给 Tauri 管理；命令层只读这份状态，不再存在 teamserver 进程或 REST 代理。
//!
//! 窗口为什么用代码创建而不写在 `tauri.conf.json` 的 `app.windows`：
//! 自动化端到端验证需要给 WebView2 注入 `--remote-debugging-port`，
//! 而该参数只能经 `WebviewWindowBuilder::additional_browser_args` 传入
//! （`tauri.conf.json` 没有对应字段），由 config 自动创建的窗口拿不到它。

// P3 3b：按业务域拆分的单进程命令层（直调 Arc<Core>，不走 REST）。
mod commands;
// P3 3c：core.bus → 前端 `agent:event` 的事件桥。
mod events;
// 下载落盘工具：文件名清洗与同名去重，被 local_fs 与命令层共用。
mod fs_util;
mod local_fs;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use smartlink_app::{BootOptions, Core};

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

/// 启动失败诊断文件名：写在 exe 同级目录，供 release 双击（无控制台）时排查。
const STARTUP_ERROR_LOG_NAME: &str = "SmartLink-startup-error.log";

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

/// 单例锁端口：只 bind 不 accept，进程退出时由操作系统自动释放。
///
/// 为什么不用文件锁：Windows 上进程被强杀后锁文件可能残留；
/// TCP 端口随进程销毁自动释放，逻辑更简单，也不会污染用户目录。
const SINGLE_INSTANCE_PORT: u16 = 50199;

/// 单例端口被占用时，bind 重试次数。
///
/// 上一次进程刚退出时端口可能还在 TIME_WAIT，立刻 bind 会失败；
/// 短暂重试几次可以避免把「刚关闭又双击」误判成「已有实例在跑」。
const SINGLE_INSTANCE_ACQUIRE_ATTEMPTS: u32 = 10;

/// 单例端口 bind 重试间隔（毫秒）。
const SINGLE_INSTANCE_RETRY_DELAY_MS: u64 = 200;

/// 窗口置前的轮询次数：窗口是 `.setup()` 里用代码创建的，
/// 唤醒线程可能比窗口更早拿到连线，必须等窗口出现。
const FOCUS_RETRY_ATTEMPTS: u32 = 100;

/// 窗口置前的轮询间隔（毫秒），配合上面的次数约等于最多等 10 秒。
const FOCUS_RETRY_DELAY_MS: u64 = 100;

/// 取得单例锁的结果。
enum SingleInstance {
    /// 本进程拿到了锁，里面是待 accept 的监听器。
    Acquired(std::net::TcpListener),
    /// 已有 SmartLink 实例在运行（唤醒信号已发出）。
    AlreadyRunning,
    /// 端口被其他程序占用：既 bind 不上，也连不通。
    PortBusy,
}

/// 尝试取得单例锁；已有实例在运行时返回 None。
///
/// bind 失败不一定是「已有实例」：也可能是别的程序占着这个端口。
/// 用 TCP 连接区分两种情况，避免把「端口冲突」误报成「已在运行」。
fn acquire_single_instance() -> SingleInstance {
    let address = ("127.0.0.1", SINGLE_INSTANCE_PORT);
    for attempt in 0..SINGLE_INSTANCE_ACQUIRE_ATTEMPTS {
        match std::net::TcpListener::bind(address) {
            Ok(listener) => return SingleInstance::Acquired(listener),
            Err(_) => {
                // 能连上说明这个端口确实有进程在监听，按「已有实例」处理。
                if std::net::TcpStream::connect(address).is_ok() {
                    return SingleInstance::AlreadyRunning;
                }
                if attempt + 1 < SINGLE_INSTANCE_ACQUIRE_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_millis(
                        SINGLE_INSTANCE_RETRY_DELAY_MS,
                    ));
                }
            }
        }
    }
    SingleInstance::PortBusy
}

/// 弹窗告知用户启动结果。
///
/// release 版是 `windows_subsystem = "windows"`，没有控制台；只写 `eprintln`
/// 用户看不到任何东西。之前第二次双击就是「闪一下就没了」，看不出是已在运行。
fn show_startup_notice(title: &str, body: &str) {
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Info)
        .set_title(title)
        .set_description(body)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// 通知已在运行的实例把主窗口提到前台（尽力而为，失败不影响退出）。
fn signal_running_instance() {
    use std::io::Write;
    if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", SINGLE_INSTANCE_PORT)) {
        let _ = stream.write_all(b"focus");
    }
}

/// 单例唤醒循环：阻塞等待后启动实例的连线，每次连线都把主窗口置前。
fn spawn_instance_focus_thread<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    listener: std::net::TcpListener,
) {
    std::thread::spawn(move || {
        for _ in listener.incoming() {
            focus_main_window(&app);
        }
    });
}

/// 把主窗口提到前台；窗口尚未创建时短暂重试。
///
/// 唤醒线程在 `.setup()` 里就可能收到第二次启动的连线，而主窗口是随后才
/// 用代码创建的。以前拿到 None 就直接放弃，表现成「双击第二次毫无反应」。
fn focus_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    for _ in 0..FOCUS_RETRY_ATTEMPTS {
        if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
            // 最小化时先还原，否则 set_focus 只会在任务栏闪一下。
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(FOCUS_RETRY_DELAY_MS));
    }
}

/// 记录启动失败：终端 stderr + 诊断文件；返回实际写入的路径。
///
/// release 版没有控制台，双击失败时用户只看得到窗口闪一下。按
/// exe 同级 → `%LOCALAPPDATA%\SmartLink` → 系统临时目录依次尝试，
/// 第一个可写的目录留下文字证据；全失败返回 None，由调用方提示。
fn report_startup_error(message: &str) -> Option<PathBuf> {
    eprintln!("{message}");

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.to_path_buf());
    }
    if let Some(local) = std::env::var("LOCALAPPDATA").ok().filter(|value| !value.trim().is_empty())
    {
        candidates.push(PathBuf::from(local).join("SmartLink"));
    }
    candidates.push(std::env::temp_dir());

    for dir in candidates {
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let log_path = dir.join(STARTUP_ERROR_LOG_NAME);
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path)
        {
            let _ = writeln!(file, "[unix={timestamp}] {message}");
            return Some(log_path);
        }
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
            .title("SmartLink · 会话总览")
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
    // 日志级别由 boot 阶段固定注入（调试 debug / 发布 info），不依赖外部 RUST_LOG。
    // 这里不改进程环境变量：edition 2024 下 env 写入是 unsafe，本 crate 禁止 unsafe。

    // 单例保护：两个实例会同时打开同一个 SQLite 与同一批 listener，
    // 后启动的实例会抢端口并覆盖运行期状态，必须只留一个。
    // 任何「启动不了」的分支都要给用户可见提示，不能静默 return。
    let instance_listener = match acquire_single_instance() {
        SingleInstance::Acquired(listener) => listener,
        SingleInstance::AlreadyRunning => {
            signal_running_instance();
            show_startup_notice(
                "SmartLink 已在运行",
                "已经有一个 SmartLink 窗口在运行，本次启动已把那个窗口提到前台。\n\n如果看不到窗口，请在任务栏里找到它；也可以先结束 SmartLink 进程再重新启动。",
            );
            return;
        }
        SingleInstance::PortBusy => {
            let _ = report_startup_error(&format!(
                "本地单例端口 {SINGLE_INSTANCE_PORT} 被其他程序占用，无法区分是否已有实例"
            ));
            show_startup_notice(
                "SmartLink 无法启动",
                &format!(
                    "本地端口 {SINGLE_INSTANCE_PORT} 被其他程序占用。\n\n请关闭占用该端口的程序后重试。"
                ),
            );
            std::process::exit(1);
        }
    };

    // Core::boot 必须在 Tokio 运行时内调用：数据库、listener、AI 与屏幕
    // UDP 中继都会在当前 runtime 上 spawn 后台任务。日志也在 boot 内部初始化，
    // 这里不能再调用一次，否则全局 subscriber 重复注册会直接启动失败。
    let options = BootOptions::default();
    let core = match tauri::async_runtime::block_on(Core::boot(options)) {
        Ok(core) => Arc::new(core),
        Err(error) => {
            // 日志可能尚未就绪（例如日志目录不可写），只能把诊断写进文件并弹窗，
            // 否则 release 双击启动失败时用户看不到任何原因。
            let message = format!("SmartLink 启动失败：{error}");
            let path = report_startup_error(&message);
            let where_hint = path
                .as_ref()
                .map(|path| format!("诊断信息已写入：{}", path.display()))
                .unwrap_or_else(|| "诊断信息写入失败，请检查安装目录权限。".to_string());
            show_startup_notice(
                "SmartLink 启动失败",
                &format!("{error}\n\n{where_hint}\n请修正配置后重试。"),
            );
            std::process::exit(1);
        }
    };

    // 事件循环退出时要再拿到一次 Core；manage 会移走原引用。
    let shutdown_core = Arc::clone(&core);

    let builder = tauri::Builder::default()
        .manage(core)
        .invoke_handler(tauri::generate_handler![
            // 3b-1：agent 域与文件传输域改走 CoreCommand 直调。
            commands::agents::agent_list,
            commands::agents::agent_show,
            commands::agents::agent_exec,
            commands::agents::agent_send_raw,
            commands::agents::agent_task,
            commands::agents::agent_output,
            commands::agents::agent_kill,
            commands::files::agent_upload_file,
            commands::files::agent_upload_cancel,
            commands::files::agent_download,
            // 3b-2：listener 域改走会话命令直调。
            commands::listeners::listener_list,
            commands::listeners::listener_create,
            commands::listeners::listener_toggle,
            commands::listeners::listener_update,
            commands::listeners::listener_delete,
            commands::listeners::listener_reload_tls,
            commands::listeners::listener_pick_tls_file,
            commands::listeners::listener_export_tls_cert,
            // 3b-3：payload 域改走会话命令直调。
            commands::payloads::payload_build,
            commands::payloads::payload_list,
            // 3d-3b：载荷文件 / 构建任务 / 能力探测直调。
            commands::payloads::payload_job,
            commands::payloads::payload_capabilities,
            commands::payload_files::payload_delete,
            commands::payload_files::payload_download,
            // 3d-3d：抓取结果（列表 / 原始字节预览 / 落盘下载目录或指定目录）。
            commands::loot::loot_list,
            commands::loot::loot_get_bytes,
            commands::loot::loot_save_to_download,
            commands::loot::loot_save_to_dir,
            // 3d-3d-2：抓取结果删除 / 批量另存 / 按抓取时间排序查询。
            commands::loot_ops::loot_delete,
            commands::loot_ops::loot_save_many_to_download,
            commands::loot_ops::loot_query_ordered,
            // 3d-3e-1：知识库改走 AiRuntime 直调（列表 / 蒸馏 / 入库 / 删除）。
            commands::knowledge::knowledge_list,
            commands::knowledge::knowledge_distill,
            commands::knowledge::knowledge_save,
            commands::knowledge::knowledge_delete,
            // B9 / C1–C3：技能读写四命令（设置页「技能工具」）。
            commands::skills::skill_list,
            commands::skills::skill_read,
            commands::skills::skill_write,
            commands::skills::skill_delete,
            // B9 / C7–C9：MCP 客户端四命令（设置页「MCP 服务」）。
            commands::mcp::mcp_list_servers,
            commands::mcp::mcp_add_server,
            commands::mcp::mcp_remove_server,
            commands::mcp::mcp_refresh,
            // B10 / C4：长期记忆四命令（AI 面板「长期记忆」页签）。
            commands::memory::memory_list,
            commands::memory::memory_history,
            commands::memory::memory_write,
            commands::memory::memory_delete,
            // 3d-3e-2：运行状态与路径改走 CoreDispatch 直调（原 /api/v1/health）。
            commands::server::server_health,
            commands::server::server_paths,
            // 系统信息页：用系统文件管理器打开数据目录。
            commands::server::server_reveal_data,
            // 3b-4 / WP-1.4：屏幕帧走 FrameSink（支持 Channel 实时推流与快照拉取）。
            commands::screen::screen_frame,
            commands::screen::screen_stream_attach,
            commands::screen::screen_keyframe,
            commands::screen::screen_stats,
            // 3b-5：AI run 改走 AiRuntime 直调，流式 token 走 ai:token 事件。
            commands::ai::ai_run,
            commands::ai::ai_cancel,
            // 4a：AI 供应商与密钥改由设置页写入本地 SQLite（明文）。
            commands::ai_settings::ai_settings_get,
            commands::ai_settings::ai_settings_set,
            // 3b-6：SOCKS5 中继（直调 SocketRelayManager）与反向端口转发（CommandID 2540）。
            commands::sockets::socks_list,
            commands::sockets::socks_add,
            commands::sockets::socks_kill,
            commands::sockets::socks_clear,
            commands::sockets::rportfwd_list,
            commands::sockets::rportfwd_add,
            commands::sockets::rportfwd_remove,
            commands::sockets::rportfwd_clear,
            // 3b-7：运行日志页只读 exe 同级 logs/，按字节偏移增量读取。
            commands::logs::logs_list,
            commands::logs::logs_tail,
            // 远程目标簿与凭据保险箱（M1）：目标 CRUD + 口令存取。
            commands::remote::remote_list_targets,
            commands::remote::remote_create_target,
            commands::remote::remote_update_target,
            commands::remote::remote_delete_target,
            commands::remote::remote_save_credential,
            commands::remote::remote_has_credential,
            // 远程会话：生命周期、SSH PTY 终端与 RDP 画面/输入/剪贴板/声音。
            commands::remote_session::remote_status,
            commands::remote_session::remote_open,
            commands::remote_session::remote_close,
            commands::remote_session::remote_ssh_write_utf8,
            commands::remote_session::remote_ssh_attach,
            commands::remote_session::remote_ssh_resize,
            commands::remote_session::remote_rdp_attach,
            commands::remote_session::remote_rdp_input,
            commands::remote_session::remote_rdp_resize,
            commands::remote_session::remote_rdp_clipboard_attach,
            commands::remote_session::remote_rdp_clipboard_set,
            commands::remote_session::remote_rdp_clipboard_set_files,
            commands::remote_session::remote_rdp_audio_attach,
            commands::system_clipboard::system_clipboard_read,
            commands::system_clipboard::system_clipboard_read_text,
            commands::system_clipboard::system_clipboard_write_text,
            commands::system_clipboard::system_clipboard_write_files,
            commands::remote_pointer::remote_rdp_pointer_attach,
            local_fs::local_list,
            local_fs::local_file_stat,
            // SFTP 文件面板：目录浏览与 256 KiB 分块读写，协议实现在 core。
            commands::remote_sftp::remote_sftp_pwd,
            commands::remote_sftp::remote_sftp_list,
            commands::remote_sftp::remote_sftp_read,
            commands::remote_sftp::remote_sftp_write,
            commands::remote_sftp::remote_sftp_mkdir,
            commands::remote_sftp::remote_sftp_remove,
            commands::remote_sftp::remote_sftp_rename,
            commands::remote_sftp::remote_sftp_upload_file,
            commands::remote_sftp::remote_sftp_download_file,
        ])
        .setup(move |app| {
            use tauri::Manager;
            // 窗口在此创建：走到这里时 Runtime 已就绪，可以安全建窗口。
            build_main_window(app.handle())?;
            // 单例唤醒线程放在建窗之后：线程一启动就可能在 accept 上阻塞，
            // 先建窗可以让第一次唤醒直接命中窗口，不必走重试分支。
            spawn_instance_focus_thread(app.handle().clone(), instance_listener);
            // 3c 事件桥：把 core.bus 的操作员事件推成前端 `agent:event`。
            // 文件上传 / 下载与目录列表都靠这条通道收回执。
            let core = app.state::<Arc<Core>>().inner().clone();
            events::spawn_event_bridge(app.handle().clone(), core);
            Ok(())
        })
        .build(tauri::generate_context!());

    let app = match builder {
        Ok(app) => app,
        Err(error) => {
            // 应用没起来就先把已经启动的 listener 与数据库收干净。
            let _ = report_startup_error(&format!("Tauri 应用初始化失败：{error}"));
            tauri::async_runtime::block_on(shutdown_core.shutdown());
            std::process::exit(1);
        }
    };

    app.run(move |_app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            // 进程退出前停 listener、排空回调，再关闭数据库连接池。
            tauri::async_runtime::block_on(shutdown_core.shutdown());
        }
    });
}
