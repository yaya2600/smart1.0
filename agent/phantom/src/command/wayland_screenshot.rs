//! Wayland 原生会话截图兜底（`CommandScreenshot` 2510 的第一优先链路）。
//!
//! 背景：纯 Wayland 会话下 X11 截图永远拿不到真实桌面 —— 靶机上常驻 Xvfb，
//! `DISPLAY=:99` 那一路只会返回黑屏。GNOME 提供了一条零依赖的官方直连路线：
//!
//! 1. GNOME Shell 的 `DBusSenderChecker` 白名单里有 `org.gnome.Screenshot`；
//! 2. 白名单校验方式是「调用者的 unique name == 白名单名字的 owner」；
//! 3. 任何会话内进程都可以 `RequestName("org.gnome.Screenshot")` 抢注，
//!    抢到后自己就成了「白名单 owner」；
//! 4. 随后调用 `org.gnome.Shell.Screenshot.Screenshot(true, false, path)`
//!    即可由合成器直接把桌面写成 PNG。
//!
//! 硬约束：dbus-daemon 拒绝非总线属主 uid 的 EXTERNAL 认证，所以 root 运行的
//! Phantom 不能直接连 `/run/user/1000/bus`。这里的做法是 **以会话 uid 重新执行
//! 自身**（`/proc/self/exe --phantom-wayland-screenshot ...`），
//! 在 `pre_exec` 里 `setgroups/setgid/setuid` 降到会话用户，再由子进程完成全部
//! D-Bus 交互。父进程只负责等待、读结果文件、清理。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::dbus_session::{SessionBus, append_string, append_u32, read_body_u32};

/// 隐藏子命令名：只有本模块自己会拼这个参数。
pub(super) const HELPER_FLAG: &str = "--phantom-wayland-screenshot";
/// 子进程正常结束的退出码。
const HELPER_EXIT_SUCCESS: i32 = 0;
/// 子进程失败的退出码。
const HELPER_EXIT_FAILURE: i32 = 1;
/// 总是存在的自身可执行文件路径；二进制被删除后该魔术链接仍可 exec。
const SELF_EXEC_PATH: &str = "/proc/self/exe";
/// 会话运行时目录的根。
const RUNTIME_ROOT: &str = "/run/user";
/// 会话总线 socket 文件名。
const BUS_SOCKET: &str = "bus";
/// Wayland 合成器 socket 文件名。
const WAYLAND_SOCKET: &str = "wayland-0";
/// GNOME Shell 截图白名单里的名字，抢注它就能通过调用者校验。
const GNOME_SCREENSHOT_NAME: &str = "org.gnome.Screenshot";
/// GNOME Shell 截图服务总线名。
const GNOME_SHELL_SCREENSHOT_DEST: &str = "org.gnome.Shell.Screenshot";
/// GNOME Shell 截图服务对象路径。
const GNOME_SHELL_SCREENSHOT_PATH: &str = "/org/gnome/Shell/Screenshot";
/// GNOME Shell 截图服务接口名。
const GNOME_SHELL_SCREENSHOT_IFACE: &str = "org.gnome.Shell.Screenshot";
/// `RequestName` 返回码：本次抢注成功，成为主 owner。
const REQUEST_NAME_PRIMARY_OWNER: u32 = 1;
/// `RequestName` 返回码：本来就是这个名字的 owner。
const REQUEST_NAME_ALREADY_OWNER: u32 = 4;
/// `RequestName` 标志位：0 表示默认（不排队、不替换）。
const REQUEST_NAME_FLAGS_NONE: u32 = 0;
/// 自旋等待子进程的间隔。
const HELPER_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// 子进程整体超时：合成器截图 + 落盘正常在 1 秒内完成，给足余量。
const HELPER_TIMEOUT: Duration = Duration::from_secs(15);
/// PNG 文件头，用来确认拿到的是图片而不是空文件或错误页。
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// 解析 uid 对应 gid 时 `getpwuid_r` 的缓冲区大小，1 KiB 足够放下常见 passwd 行。
const PASSWD_BUFFER_LEN: usize = 1024;
/// 截图临时目录。固定用 `/tmp`：root 父进程与降权后的会话用户都要能写，
/// 只有世界可写的粘滞位目录同时满足两边；不跟随 `TMPDIR`，避免子进程写不进去。
const SHARED_TEMP_DIR: &str = "/tmp";

/// 一个可用的 Wayland 会话：uid 决定 D-Bus 认证身份，bus_path 决定连哪条总线。
pub(super) struct WaylandSession {
    /// 会话用户的 uid，也是会话总线的属主。
    pub uid: u32,
    /// `/run/user/<uid>`，子进程要把它设置成 `XDG_RUNTIME_DIR`。
    pub runtime_dir: PathBuf,
    /// 会话总线 socket 的绝对路径。
    pub bus_path: PathBuf,
}

/// 找出当前活跃的 Wayland 会话；没有就返回 `None`，调用方继续走其它截图链路。
///
/// 判定顺序：
/// 1. 扫描 `/run/user/<uid>/` 下同时存在 `wayland-0` 与 `bus` 的目录；
/// 2. 若 `loginctl` 可用，用 `Type=wayland` + `Active=yes` 精确过滤；
/// 3. `loginctl` 不可用（精简容器）时退化为「socket 存在即认为活跃」。
pub(super) fn detect_session() -> Option<WaylandSession> {
    let candidates = runtime_candidates();
    if candidates.is_empty() {
        return None;
    }

    let active_uids = loginctl_wayland_uids();
    for (uid, runtime_dir) in candidates {
        let is_active = match &active_uids {
            Some(uids) => uids.contains(&uid),
            None => true,
        };
        if !is_active {
            continue;
        }
        let bus_path = runtime_dir.join(BUS_SOCKET);
        if !bus_path.exists() {
            continue;
        }
        return Some(WaylandSession { uid, runtime_dir, bus_path });
    }
    None
}

/// 采集一张 Wayland 桌面截图，返回 PNG 字节。
///
/// 当前进程是 root 且会话属于别的 uid 时，会以会话 uid 重新执行自身；
/// 否则直接在本进程内完成 D-Bus 调用。
pub(super) fn capture(session: &WaylandSession) -> Result<Vec<u8>, String> {
    let output_path = temp_output_path();
    let _ = fs::remove_file(&output_path);

    // SAFETY: geteuid 无参数、不写内存，只返回当前进程有效 uid。
    let effective_uid = unsafe { libc::geteuid() };
    let mut command = Command::new(self_exec_path());
    command
        .arg(HELPER_FLAG)
        .arg(session.uid.to_string())
        .arg(&session.bus_path)
        .arg(&output_path)
        .env("XDG_RUNTIME_DIR", &session.runtime_dir)
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address(&session.bus_path))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    // 非 root 又不在目标会话里时，既不能降权也不能冒用别人的总线身份。
    if effective_uid != 0 && effective_uid != session.uid {
        return Err(format!("当前 uid {effective_uid} 无法访问 uid {} 的会话总线", session.uid));
    }

    // 降权动作放在子进程内部（见 `drop_privileges_to`），父进程这里只负责
    // 以原身份 exec 自身。原因：若在 pre_exec 里先 setuid 再 exec，二进制
    // 一旦放在 root-only 目录（如 /root/），降权后就再也 exec 不进去；
    // 而「能不能读二进制」和「能不能用会话总线」本是两件互不相干的事。

    let mut child =
        command.spawn().map_err(|error| format!("启动 Wayland 截图子进程失败: {error}"))?;

    let deadline = Instant::now() + HELPER_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&output_path);
                    return Err(format!(
                        "Wayland 截图子进程超时（{} 秒）",
                        HELPER_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(HELPER_POLL_INTERVAL);
            }
            Err(error) => {
                let _ = fs::remove_file(&output_path);
                return Err(format!("等待 Wayland 截图子进程失败: {error}"));
            }
        }
    };

    let mut stderr_text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut stderr_text);
    }

    if !status.success() {
        let _ = fs::remove_file(&output_path);
        let detail = stderr_text.trim();
        return Err(if detail.is_empty() {
            format!("Wayland 截图子进程退出码 {:?}，没有输出错误信息", status.code())
        } else {
            format!("Wayland 截图子进程失败: {detail}")
        });
    }

    let data = fs::read(&output_path).map_err(|error| {
        format!("读取 Wayland 截图文件 {} 失败: {error}", output_path.display())
    })?;
    let _ = fs::remove_file(&output_path);

    if !data.starts_with(&PNG_MAGIC) {
        return Err(format!("Wayland 截图返回的不是 PNG（{} 字节）", data.len()));
    }
    Ok(data)
}

/// 隐藏子命令入口：供 `main` 在解析配置之前调用。
///
/// 返回 `None` 表示本次不是子进程调用，继续走正常 agent 流程；
/// 返回 `Some(exit_code)` 表示已经完成截图任务，按该退出码结束进程。
pub fn run_helper_from_args() -> Option<i32> {
    let mut args = std::env::args();
    let _program = args.next();
    if args.next().as_deref() != Some(HELPER_FLAG) {
        return None;
    }

    let uid = args.next().and_then(|value| value.parse::<u32>().ok());
    let bus_path = args.next();
    let output_path = args.next();
    let (Some(uid), Some(bus_path), Some(output_path)) = (uid, bus_path, output_path) else {
        eprintln!("phantom wayland helper: 参数不完整（需要 uid、总线路径、输出路径）");
        return Some(HELPER_EXIT_FAILURE);
    };

    Some(match capture_in_session(uid, &bus_path, &output_path) {
        Ok(()) => HELPER_EXIT_SUCCESS,
        Err(error) => {
            eprintln!("phantom wayland helper: {error}");
            HELPER_EXIT_FAILURE
        }
    })
}

/// 以会话用户身份完成「抢注名字 → 请合成器截图 → 落盘」的完整流程。
fn capture_in_session(uid: u32, bus_path: &str, output_path: &str) -> Result<(), String> {
    // agent 通常以 root 运行，而会话总线只认属主 uid 的 EXTERNAL 认证，
    // 所以在连总线之前先把本进程降权到会话用户。
    drop_privileges_to(uid)?;

    // 父进程传进来的是裸 socket 路径（/run/user/1000/bus），这里补成
    // D-Bus 地址规范；已经带 `unix:` 前缀时原样使用，便于手工联调。
    let address = if bus_path.starts_with("unix:") {
        bus_path.to_string()
    } else {
        bus_address(Path::new(bus_path))
    };
    let mut bus = SessionBus::connect(&address, uid)?;
    // 总线要求：任何业务调用之前必须先 Hello。
    bus.hello()?;

    // 抢注白名单名字。返回 1（本次抢到）或 4（本来就是自己）才继续；
    // 返回 3（EXISTS）说明真正的 gnome-screenshot 在跑，此时白名单校验
    // 对不上自己的 unique name，强行调用只会得到 AccessDenied。
    let mut request_body = Vec::new();
    append_string(&mut request_body, GNOME_SCREENSHOT_NAME);
    append_u32(&mut request_body, REQUEST_NAME_FLAGS_NONE);
    let reply = bus.call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        "su",
        &request_body,
    )?;
    let code = read_body_u32(&reply, 0).ok_or("RequestName 返回体太短")?;
    if code != REQUEST_NAME_PRIMARY_OWNER && code != REQUEST_NAME_ALREADY_OWNER {
        return Err(format!("无法抢注 {GNOME_SCREENSHOT_NAME}（RequestName 返回码 {code}）"));
    }

    // 参数是 (bbs)：success=true, flash=false, 输出绝对路径。
    // D-Bus 的 bool 在线上占 4 字节，不是 1 字节。
    let mut screenshot_body = Vec::new();
    append_u32(&mut screenshot_body, 1);
    append_u32(&mut screenshot_body, 0);
    append_string(&mut screenshot_body, output_path);
    let reply = bus.call(
        GNOME_SHELL_SCREENSHOT_DEST,
        GNOME_SHELL_SCREENSHOT_PATH,
        GNOME_SHELL_SCREENSHOT_IFACE,
        "Screenshot",
        "bbs",
        &screenshot_body,
    )?;

    let success = read_body_u32(&reply, 0).ok_or("Screenshot 返回体太短")?;
    if success == 0 {
        return Err("合成器拒绝截图（success=false）".to_string());
    }

    let data =
        fs::read(output_path).map_err(|error| format!("读不到截图文件 {output_path}: {error}"))?;
    if data.is_empty() {
        return Err("截图文件是空的".to_string());
    }
    if !data.starts_with(&PNG_MAGIC) {
        return Err("截图文件不是 PNG".to_string());
    }
    Ok(())
}

/// 若当前是 root 且目标 uid 不是 root，就把本进程降权到目标用户。
///
/// 顺序固定为 `setgroups` → `setgid` → `setuid`：先清附加组，否则降权后
/// 仍保留 root 的组权限；`setuid` 放最后，一旦成功就不可逆。
fn drop_privileges_to(uid: u32) -> Result<(), String> {
    // SAFETY: geteuid 无参数、不写内存，只返回当前进程有效 uid。
    let effective_uid = unsafe { libc::geteuid() };
    if effective_uid != 0 || uid == 0 {
        return Ok(());
    }

    let gid = resolve_gid(uid).ok_or_else(|| format!("找不到 uid {uid} 对应的 gid"))?;
    // SAFETY: 三个调用都是进程级系统调用，参数为普通整数；不涉及内存安全，
    // 失败通过返回值体现。调用成功后本进程不再具备 root 权限。
    unsafe {
        if libc::setgroups(0, std::ptr::null()) != 0 {
            return Err(format!("setgroups 失败: {}", std::io::Error::last_os_error()));
        }
        if libc::setgid(gid) != 0 {
            return Err(format!("setgid({gid}) 失败: {}", std::io::Error::last_os_error()));
        }
        if libc::setuid(uid) != 0 {
            return Err(format!("setuid({uid}) 失败: {}", std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// 列出 `/run/user/<uid>` 里同时具备 Wayland socket 的候选会话，按 uid 升序。
fn runtime_candidates() -> Vec<(u32, PathBuf)> {
    let Ok(entries) = fs::read_dir(RUNTIME_ROOT) else {
        // 非 systemd 环境或权限不足：没有会话运行时目录，直接判为无 Wayland。
        return Vec::new();
    };

    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let Ok(uid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let runtime_dir = entry.path();
        if !runtime_dir.join(WAYLAND_SOCKET).exists() {
            continue;
        }
        if !runtime_dir.join(BUS_SOCKET).exists() {
            continue;
        }
        candidates.push((uid, runtime_dir));
    }
    candidates.sort_by_key(|(uid, _)| *uid);
    candidates
}

/// 用 `loginctl` 找出处于 `wayland` 且 `active` 的图形会话对应的 uid。
///
/// 返回 `None` 表示 `loginctl` 不可用（命令不存在或执行失败），
/// 此时调用方退化为「socket 存在即认为活跃」。
fn loginctl_wayland_uids() -> Option<Vec<u32>> {
    let output = Command::new("loginctl").args(["list-sessions", "--no-legend"]).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut uids = Vec::new();
    for line in text.lines() {
        // 列顺序：SESSION UID USER SEAT LEADER CLASS TTY IDLE SINCE。
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 7 {
            continue;
        }
        let Ok(session_id) = fields[0].parse::<u64>() else {
            continue;
        };
        let Ok(uid) = fields[1].parse::<u32>() else {
            continue;
        };
        let class = fields[5];
        let tty = fields[6];
        // 只要图形会话（class=user 且挂在 tty 上）；manager/manager-early 不是桌面。
        if class != "user" || tty == "-" {
            continue;
        }
        if session_is_active_wayland(session_id) {
            uids.push(uid);
        }
    }
    Some(uids)
}

/// 查询单个 logind 会话是不是「活跃的 Wayland 图形会话」。
fn session_is_active_wayland(session_id: u64) -> bool {
    let Ok(output) = Command::new("loginctl")
        .args(["show-session", &session_id.to_string(), "-p", "Type", "-p", "Active"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut is_wayland = false;
    let mut is_active = false;
    for line in text.lines() {
        if line.trim() == "Type=wayland" {
            is_wayland = true;
        }
        if line.trim() == "Active=yes" {
            is_active = true;
        }
    }
    is_wayland && is_active
}

/// 查询 uid 对应的 gid；失败返回 `None`。
fn resolve_gid(uid: u32) -> Option<u32> {
    let mut buffer = vec![0u8; PASSWD_BUFFER_LEN];
    // SAFETY: `libc::passwd` 是纯 C 结构体，全零是合法初始值；
    // 缓冲区与结构体指针都指向本函数栈/堆上有效内存，生命周期覆盖调用。
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: getpwuid_r 会写 `record` 与 `buffer`，二者都可写且大小已给出；
    // 返回值 0 表示成功，result 非空表示找到了用户。
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut record,
            buffer.as_mut_ptr().cast::<libc::c_char>(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    Some(record.pw_gid)
}

/// 自身可执行文件路径：优先 `/proc/self/exe`（二进制被删除也能 exec）。
fn self_exec_path() -> PathBuf {
    let proc_path = PathBuf::from(SELF_EXEC_PATH);
    if proc_path.exists() {
        return proc_path;
    }
    std::env::current_exe().unwrap_or(proc_path)
}

/// 拼出会话总线地址；`unix:path=` 是 D-Bus 地址规范里最常见的写法。
fn bus_address(bus_path: &Path) -> String {
    format!("unix:path={}", bus_path.display())
}

/// 每次调用生成互不相同的临时输出路径，降低同名覆盖和软链接抢占的风险。
fn temp_output_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let nonce: u64 = rand::random();
    Path::new(SHARED_TEMP_DIR)
        .join(format!(".phantom-wayland-{}-{nanos}-{nonce:016x}.png", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在没有 `/run/user` 的环境（Windows 本机、精简容器）必须安全返回空表。
    #[test]
    fn runtime_candidates_handles_missing_root() {
        let candidates = runtime_candidates();
        // 只能断言不 panic；有 /run/user 的机器上可能非空。
        assert!(candidates.len() <= 64);
        assert!(candidates.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    }

    /// 会话总线地址必须是 `unix:path=<绝对路径>`。
    #[test]
    fn bus_address_is_unix_path_form() {
        let address = bus_address(Path::new("/run/user/1000/bus"));
        assert_eq!(address, "unix:path=/run/user/1000/bus");
    }

    /// 临时文件路径必须落在临时目录、带 png 后缀，且两次调用不重名。
    #[test]
    fn temp_output_paths_are_unique_png_files() {
        let first = temp_output_path();
        let second = temp_output_path();
        assert_ne!(first, second);
        assert_eq!(first.extension().and_then(|value| value.to_str()), Some("png"));
        assert_eq!(first.parent(), Some(Path::new(SHARED_TEMP_DIR)));
    }

    /// 隐藏子命令的识别只看第一个参数，不能误吞正常 agent 启动参数。
    #[test]
    fn helper_flag_matches_only_exact_argument() {
        assert_eq!(HELPER_FLAG, "--phantom-wayland-screenshot");
        assert!(!HELPER_FLAG.starts_with("--phantom-wayland-screenshot="));
    }
}
