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

use std::io::Write;
use std::path::{Path, PathBuf};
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

/// 从可执行文件所在目录开始逐级向上查找默认 profile。
///
/// 双击 `target\debug\SmartLink.exe` 时，工作目录是 `target\debug`，仓库根目录的
/// `profiles/` 不在当前工作目录下。这里从 exe 所在目录向上走，直到磁盘根目录，
/// 找到第一个存在的 `<目录>/<相对路径>` 就返回。
fn find_profile_upwards(start_dir: &Path, relative: &Path) -> Option<PathBuf> {
    let mut current = Some(start_dir);
    while let Some(dir) = current {
        let candidate = dir.join(relative);
        if candidate.is_file() {
            return Some(candidate);
        }
        // 到磁盘根目录后 parent() 返回 None，循环自然结束。
        current = dir.parent();
    }
    None
}

/// 解析默认 profile：当前工作目录优先，找不到再从 exe 目录向上兜底。
///
/// 显式传入的 `--profile` 或环境变量不会走到这里，因此优先级保持不变。
fn locate_default_profile(
    default_path: &Path,
    current_dir: &Path,
    exe_dir: Option<&Path>,
) -> PathBuf {
    // 当前工作目录能命中时保持旧行为：从仓库根目录启动仍然读仓库根的 profiles。
    let from_current_dir = current_dir.join(default_path);
    if from_current_dir.is_file() {
        return from_current_dir;
    }

    // 双击 exe 时 cwd 通常是 exe 目录；从 exe 目录向上找仓库根的 profiles。
    if let Some(exe_dir) = exe_dir
        && let Some(found) = find_profile_upwards(exe_dir, default_path)
    {
        return found;
    }

    // 都没找到时保留原始默认值，让 Core::boot 报出原来的路径与错误。
    default_path.to_path_buf()
}

/// 用调用方提供的目录与实际 exe 目录解析 profile 路径，便于单测不碰真实进程环境。
fn resolve_profile_path_with(
    args: impl IntoIterator<Item = String>,
    env_profile: Option<&str>,
    current_dir: &Path,
    exe_dir: Option<&Path>,
) -> PathBuf {
    let resolved = resolve_profile_path_from(args, env_profile);
    let default_path = BootOptions::default().profile_path;
    if resolved != default_path {
        return resolved;
    }
    locate_default_profile(&default_path, current_dir, exe_dir)
}

/// 读取真实进程环境并解析 profile 路径。
fn resolve_profile_path() -> PathBuf {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_profile = std::env::var(ENV_PROFILE).ok();
    let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // current_exe 在正常安装/构建环境下必定成功；失败时不兜底，保留原默认路径。
    let exe_dir =
        std::env::current_exe().ok().and_then(|path| path.parent().map(Path::to_path_buf));
    resolve_profile_path_with(args, env_profile.as_deref(), &current_dir, exe_dir.as_deref())
}

/// 记录启动失败：终端 stderr + exe 同级诊断文件。
///
/// release 版 `windows_subsystem = "windows"` 没有控制台，双击失败时用户只看得到
/// 窗口闪一下。把错误追加到 exe 同级的固定文件，至少留下可排查的文字证据。
fn report_startup_error(message: &str) {
    eprintln!("{message}");

    let log_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(std::env::temp_dir);
    let log_path = log_dir.join(STARTUP_ERROR_LOG_NAME);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = writeln!(file, "[unix={timestamp}] {message}");
    }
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
            report_startup_error(&format!(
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
    let options = BootOptions { profile_path: resolve_profile_path(), ..BootOptions::default() };
    let core = match tauri::async_runtime::block_on(Core::boot(options)) {
        Ok(core) => Arc::new(core),
        Err(error) => {
            // 日志可能尚未就绪（例如日志目录不可写），只能用 stderr 兜底。
            report_startup_error(&format!("SmartLink 启动失败：{error}"));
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
            // 3d-3e-1：知识库改走 AiRuntime 直调（列表 / 蒸馏 / 入库 / 删除）。
            commands::knowledge::knowledge_list,
            commands::knowledge::knowledge_distill,
            commands::knowledge::knowledge_save,
            commands::knowledge::knowledge_delete,
            // 3d-3e-2：运行状态与 profile 改走 CoreDispatch 直调（原 /api/v1/health、/api/v1/profile）。
            commands::server::server_health,
            commands::server::server_profile,
            commands::server::server_paths,
            // 系统信息页：用系统文件管理器打开 profile 所在目录。
            commands::server::server_reveal_profile,
            // 3b-4：屏幕帧改走 FrameSink 直读（拉取式，无 WebSocket）。
            commands::screen::screen_frame,
            commands::screen::screen_keyframe,
            // 3b-5：AI run 改走 AiRuntime 直调，流式 token 走 ai:token 事件。
            commands::ai::ai_run,
            commands::ai::ai_cancel,
            // 3d-3b：导航栏红点改走 AiRuntime::pending_for 直读。
            commands::ai::ai_pending,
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
            local_fs::local_list,
            local_fs::local_read_base64,
            local_fs::local_file_stat,
            local_fs::local_read_chunk,
            local_fs::local_write_base64,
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
            report_startup_error(&format!("Tauri 应用初始化失败：{error}"));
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

    /// 每个用例独立临时目录，避免残留目录让下一次断言误命中。
    fn test_dir(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("smartlink-{name}-{}-{unique}", std::process::id()))
    }

    /// 默认 profile 在当前工作目录缺失时，能从 exe 目录向上找到仓库根的 profiles。
    #[test]
    fn default_profile_falls_back_to_exe_ancestor() {
        let base = test_dir("fallback");
        let exe_dir = base.join("target").join("debug");
        let profile = base.join("profiles").join("havoc.yaotl");
        std::fs::create_dir_all(&exe_dir).expect("创建测试 exe 目录失败");
        std::fs::create_dir_all(profile.parent().expect("profile 必须有父目录"))
            .expect("创建测试 profiles 目录失败");
        std::fs::write(&profile, b"").expect("写入测试 profile 失败");

        let default_path = PathBuf::from("profiles/havoc.yaotl");
        let found = locate_default_profile(&default_path, &exe_dir, Some(&exe_dir));
        assert_eq!(found, profile);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 当前工作目录有 profiles 时仍然优先，避免改变从仓库根启动的旧行为。
    #[test]
    fn current_dir_profile_wins_over_exe_ancestor() {
        let base = test_dir("cwd-first");
        let cwd = base.join("work");
        let cwd_profile = cwd.join("profiles").join("havoc.yaotl");
        let exe_dir = base.join("target").join("debug");
        let exe_profile = base.join("profiles").join("havoc.yaotl");
        std::fs::create_dir_all(cwd_profile.parent().expect("cwd profile 必须有父目录"))
            .expect("创建 cwd profiles 目录失败");
        std::fs::create_dir_all(&exe_dir).expect("创建测试 exe 目录失败");
        std::fs::create_dir_all(exe_profile.parent().expect("exe profile 必须有父目录"))
            .expect("创建 exe profiles 目录失败");
        std::fs::write(&cwd_profile, b"").expect("写入 cwd profile 失败");
        std::fs::write(&exe_profile, b"").expect("写入 exe profile 失败");

        let found = locate_default_profile(Path::new("profiles/havoc.yaotl"), &cwd, Some(&exe_dir));
        assert_eq!(found, cwd_profile);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 显式 --profile 不参与兜底，路径原样保留。
    #[test]
    fn explicit_profile_is_not_rewritten() {
        let base = test_dir("explicit");
        let exe_dir = base.join("target").join("debug");
        std::fs::create_dir_all(&exe_dir).expect("创建测试 exe 目录失败");

        let resolved = resolve_profile_path_with(
            ["--profile".to_string(), "custom/my.yaotl".to_string()],
            None,
            &exe_dir,
            Some(&exe_dir),
        );
        assert_eq!(resolved, PathBuf::from("custom/my.yaotl"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
