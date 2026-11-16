//! 主进程运行时：装配单进程 `Core`、创建 Tauri 窗口并进入事件循环。
//!
//! v2 只有一份状态：`smartlink_app::Core`。启动时先按 profile 完成全部业务装配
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

/// 环境变量名：命令行未给 `--profile` 时从这里读取 profile 路径。
const ENV_PROFILE: &str = "SMARTLINK_PROFILE";

/// 命令行参数：`--profile <路径>`。
const ARG_PROFILE: &str = "--profile";

/// 命令行缩写：`-p <路径>`。
const ARG_PROFILE_SHORT: &str = "-p";

/// 命令行等号写法：`--profile=<路径>` 的前缀。
const ARG_PROFILE_PREFIX: &str = "--profile=";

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

/// 尝试取得单例锁；已有实例在运行时返回 None。
fn acquire_single_instance() -> Option<std::net::TcpListener> {
    std::net::TcpListener::bind(("127.0.0.1", SINGLE_INSTANCE_PORT)).ok()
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
        use tauri::Manager;
        for _ in listener.incoming() {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                // 最小化时先还原，否则 set_focus 只会在任务栏闪一下。
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }
    });
}

/// 从命令行参数与候选环境变量解析 profile 路径。
///
/// 优先级与产品约定一致：`--profile` / `-p` 参数 > `SMARTLINK_PROFILE`
/// 环境变量 > 内置默认路径。空字符串（含纯空白）视为未设置，继续往下找，
/// 避免 shell 里误传空值把启动直接打断。
fn resolve_profile_path_from<I, S>(args: I, env_profile: Option<&str>) -> PathBuf
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut args = args.into_iter().map(Into::into);
    while let Some(arg) = args.next() {
        // 支持「--profile 路径」与「--profile=路径」两种写法，短参数同理。
        if arg == ARG_PROFILE || arg == ARG_PROFILE_SHORT {
            if let Some(value) = args.next() {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return PathBuf::from(trimmed);
                }
            }
        } else if let Some(value) = arg.strip_prefix(ARG_PROFILE_PREFIX) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }

    if let Some(value) = env_profile {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    // 默认值与 `BootOptions::default()` 共用同一个常量来源，防止两处漂移。
    BootOptions::default().profile_path
}

/// 读取真实进程环境并解析 profile 路径。
fn resolve_profile_path() -> PathBuf {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_profile = std::env::var(ENV_PROFILE).ok();
    resolve_profile_path_from(args, env_profile.as_deref())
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
    // 单例保护：两个实例会同时打开同一个 SQLite 与同一批 listener，
    // 后启动的实例会抢端口并覆盖运行期状态，必须只留一个。
    // 拿不到锁说明已有实例：连一下它的唤醒端口，让现有窗口置前，然后退出。
    let Some(instance_listener) = acquire_single_instance() else {
        signal_running_instance();
        eprintln!("SmartLink 已在运行，已请求现有窗口置前，本次启动退出");
        return;
    };

    // Core::boot 必须在 Tokio 运行时内调用：数据库、listener、AI 与屏幕
    // UDP 中继都会在当前 runtime 上 spawn 后台任务。日志也在 boot 内部初始化，
    // 这里不能再调用一次，否则全局 subscriber 重复注册会直接启动失败。
    let options = BootOptions { profile_path: resolve_profile_path(), ..BootOptions::default() };
    let core = match tauri::async_runtime::block_on(Core::boot(options)) {
        Ok(core) => Arc::new(core),
        Err(error) => {
            // 日志可能尚未就绪（例如日志目录不可写），只能用 stderr 兜底。
            eprintln!("SmartLink 启动失败：{error}");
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
            commands::agents::agent_task,
            commands::agents::agent_output,
            commands::agents::agent_kill,
            commands::files::agent_upload,
            commands::files::agent_download,
            // 3b-2：listener 域改走会话命令直调。
            commands::listeners::listener_list,
            commands::listeners::listener_create,
            commands::listeners::listener_toggle,
            commands::listeners::listener_update,
            commands::listeners::listener_delete,
            commands::listeners::listener_reload_tls,
            // 3b-3：payload 域改走会话命令直调。
            commands::payloads::payload_build,
            commands::payloads::payload_list,
            // 3d-3b：载荷文件 / 构建任务 / 能力探测直调。
            commands::payloads::payload_job,
            commands::payloads::payload_capabilities,
            commands::payload_files::payload_import,
            commands::payload_files::payload_delete,
            commands::payload_files::payload_download,
            commands::payload_files::payload_build_script,
            commands::payload_files::payload_save_build_script,
            // 3d-3d：截图 loot 改走会话命令直调（列表 / 取图 / 落盘）。
            commands::loot::loot_list,
            commands::loot::loot_get_base64,
            commands::loot::loot_save_to_download,
            // 3d-3d-2：抓取结果删除 / 批量另存 / 按抓取时间排序查询。
            commands::loot_ops::loot_delete,
            commands::loot_ops::loot_save_many_to_download,
            commands::loot_ops::loot_query_ordered,
            // 3d-3f：作业中心查询待执行队列。
            commands::jobs::job_list,
            // 3d-3e-1：知识库改走 AiRuntime 直调（列表 / 蒸馏 / 入库 / 删除）。
            commands::knowledge::knowledge_list,
            commands::knowledge::knowledge_distill,
            commands::knowledge::knowledge_save,
            commands::knowledge::knowledge_delete,
            // 3d-3e-2：运行状态与 profile 改走 CoreDispatch 直调（原 /api/v1/health、/api/v1/profile）。
            commands::server::server_health,
            commands::server::server_profile,
            commands::server::server_paths,
            // 3b-4：屏幕帧改走 FrameSink 直读（拉取式，无 WebSocket）。
            commands::screen::screen_frame,
            commands::screen::screen_keyframe,
            // 3b-5：AI run 改走 AiRuntime 直调，流式 token 走 ai:token 事件。
            commands::ai::ai_run,
            commands::ai::ai_cancel,
            // 3d-3b：导航栏红点改走 AiRuntime::pending_for 直读。
            commands::ai::ai_pending,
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
            local_fs::local_list,
            local_fs::local_read_base64,
            local_fs::local_file_stat,
            local_fs::local_read_chunk,
            local_fs::local_write_base64,
        ])
        .setup(move |app| {
            // 单例唤醒线程：后启动的实例连入即把已有窗口提到前台。
            spawn_instance_focus_thread(app.handle().clone(), instance_listener);
            use tauri::Manager;
            // 窗口在此创建：走到这里时 Runtime 已就绪，可以安全建窗口。
            build_main_window(app.handle())?;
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
            eprintln!("Tauri 应用初始化失败：{error}");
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 命令行参数优先级高于环境变量。
    #[test]
    fn profile_arg_wins_over_env() {
        let path = resolve_profile_path_from(
            ["--profile", "profiles/arg.yaotl"],
            Some("profiles/env.yaotl"),
        );
        assert_eq!(path, PathBuf::from("profiles/arg.yaotl"));
    }

    /// 支持 `--profile=路径` 的等号写法。
    #[test]
    fn profile_equals_form_is_parsed() {
        let path = resolve_profile_path_from(["--profile=profiles/eq.yaotl"], None);
        assert_eq!(path, PathBuf::from("profiles/eq.yaotl"));
    }

    /// 没有参数时回落到环境变量。
    #[test]
    fn env_used_when_arg_absent() {
        let path = resolve_profile_path_from(Vec::<String>::new(), Some("profiles/env.yaotl"));
        assert_eq!(path, PathBuf::from("profiles/env.yaotl"));
    }

    /// 参数与环境变量都为空或空白时使用内置默认路径。
    #[test]
    fn default_used_when_nothing_provided() {
        let path = resolve_profile_path_from(["--profile", "   "], Some(""));
        assert_eq!(path, BootOptions::default().profile_path);
    }
}
