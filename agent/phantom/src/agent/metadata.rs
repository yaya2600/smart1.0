//! Linux host metadata helpers for [`AgentMetadata`](crate::protocol::AgentMetadata) collection.

use std::fs;
use std::path::PathBuf;

use red_cell_common::linux_distro;

/// Return trimmed file contents, if the file exists and is readable.
pub(crate) fn read_trimmed(path: impl Into<PathBuf>) -> Option<String> {
    let path = path.into();
    fs::read_to_string(path).ok().map(|value| value.trim().to_string())
}

/// Return the NIS/YP domain name from the kernel, or `"WORKGROUP"` as fallback.
///
/// On Linux the kernel exposes the domain name via `/proc/sys/kernel/domainname`.
/// This returns `"(none)"` when no domain is configured, in which case we fall
/// back to `"WORKGROUP"` to match Windows-style Demon metadata semantics.
pub(crate) fn domain_name() -> String {
    read_trimmed("/proc/sys/kernel/domainname")
        .filter(|d| !d.is_empty() && d != "(none)")
        .unwrap_or_else(|| String::from("WORKGROUP"))
}

/// 用一条不会真正发包的 UDP connect 触发内核路由选择，返回本端源地址。
fn probe_local_ip(bind: &str, destination: &str) -> Option<String> {
    std::net::UdpSocket::bind(bind)
        .and_then(|sock| {
            sock.connect(destination)?;
            sock.local_addr()
        })
        .ok()
        .map(|addr| addr.ip().to_string())
        .filter(|ip| !ip.is_empty() && ip != "0.0.0.0" && ip != "::")
}

/// Determine the primary non-loopback address by connecting a UDP socket.
///
/// IPv4 优先，失败或纯 IPv6 主机时回退 IPv6，保证 IPv6-only Linux 节点也能
/// 上报真实内网地址而不是 `127.0.0.1`。
pub(crate) fn local_ip() -> String {
    probe_local_ip("0.0.0.0:0", "8.8.8.8:80")
        .or_else(|| probe_local_ip("[::]:0", "[2001:4860:4860::8888]:80"))
        .unwrap_or_else(|| String::from("127.0.0.1"))
}

/// Return the TID of the calling thread by reading `Pid:` from `/proc/self/status`.
///
/// On Linux the `Pid:` field in `/proc/self/status` is the thread ID (TID) of
/// the thread reading it — for the main thread this equals the process PID.
pub(crate) fn thread_id() -> u32 {
    read_trimmed("/proc/self/status")
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                line.strip_prefix("Pid:\t").and_then(|v| v.trim().parse::<u32>().ok())
            })
        })
        .unwrap_or(0)
}

/// Return the base load address of the running executable.
///
/// Parses `/proc/self/maps` to find the first mapping with execute permission,
/// which is the virtual address at which the ELF text segment was loaded.
pub(crate) fn base_address() -> u64 {
    fs::read_to_string("/proc/self/maps")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                // Format: "addr_start-addr_end perms offset dev ino pathname"
                let mut cols = line.splitn(6, ' ');
                let range = cols.next()?;
                let perms = cols.next()?;
                if !perms.contains('x') {
                    return None;
                }
                let addr_start = range.split('-').next()?;
                u64::from_str_radix(addr_start, 16).ok()
            })
        })
        .unwrap_or(0)
}

/// Parse the Linux kernel version string from `/proc/version`.
///
/// Returns `(major, minor, patch)` extracted from the version triple (e.g.
/// `"Linux version 6.8.0-50-generic ..."` → `(6, 8, 0)`).
pub(crate) fn kernel_version() -> (u32, u32, u32) {
    let raw = fs::read_to_string("/proc/version").unwrap_or_default();
    // Third whitespace-separated token is the version string, e.g. "6.8.0-50-generic".
    let ver = raw.split_whitespace().nth(2).unwrap_or("");
    let mut parts = ver.split('.');
    let major = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    // Third component may be "0-50-generic"; take only the numeric prefix.
    let patch = parts
        .next()
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor, patch)
}

/// 去掉 `/etc/os-release` 取值两侧的引号。
///
/// 该文件的取值可能写成 `ID=ubuntu`，也可能写成 `VERSION_ID="22.04"`，
/// 两种写法都要能吃。
fn unquote(raw: &str) -> &str {
    raw.trim().trim_matches(|c| c == '"' || c == '\'')
}

/// 把 `VERSION_ID` 解析成 `(主版本, 次版本)`。
///
/// 只取前两段：Ubuntu 是 `22.04`，Debian 是 `12`，Alpine 是 `3.19.1`
/// （第三段补丁号对本项目没有区分价值，忽略）。
fn parse_version_id(raw: &str) -> (u32, u32) {
    let mut parts = raw.split('.');
    let major = parts.next().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
    (major, minor)
}

/// 从 `/etc/os-release` 的文本内容解析发行版编号与版本号。
///
/// 返回 `(发行版编号, 主版本, 次版本)`。发行版不在
/// `linux_distro::LINUX_DISTROS` 里时编号为 0，teamserver 侧会退化成
/// 只显示内核版本，不会瞎猜一个名字。
pub(crate) fn parse_os_release(contents: &str) -> (u32, u32, u32) {
    let mut distro_id = linux_distro::LINUX_DISTRO_UNKNOWN;
    let mut version = (0, 0);
    for line in contents.lines() {
        let line = line.trim();
        // 只认行首的 ID=，不会误命中 ID_LIKE=。
        if let Some(value) = line.strip_prefix("ID=") {
            if let Some(distro) = linux_distro::distro_from_os_release_id(unquote(value)) {
                distro_id = distro.id;
            }
        } else if let Some(value) = line.strip_prefix("VERSION_ID=") {
            version = parse_version_id(unquote(value));
        }
    }
    (distro_id, version.0, version.1)
}

/// 读取本机 `/etc/os-release`，返回 `(发行版编号, 主版本, 次版本)`。
///
/// 文件缺失或不可读时返回全 0（未知发行版），不影响 `DEMON_INIT` 其余字段。
pub(crate) fn distro_identity() -> (u32, u32, u32) {
    fs::read_to_string("/etc/os-release").map(|contents| parse_os_release(&contents)).unwrap_or((
        linux_distro::LINUX_DISTRO_UNKNOWN,
        0,
        0,
    ))
}
pub(crate) fn parent_pid() -> u32 {
    read_trimmed("/proc/self/status")
        .and_then(|contents| {
            contents
                .lines()
                .find_map(|line| line.strip_prefix("PPid:\t"))
                .and_then(|value| value.trim().parse::<u32>().ok())
        })
        .unwrap_or_default()
}

pub(crate) fn is_elevated() -> bool {
    read_trimmed("/proc/self/status").and_then(|contents| {
        contents.lines().find_map(|line| {
            line.strip_prefix("Uid:\t").and_then(|value| {
                value.split_whitespace().next().and_then(|first| first.parse::<u32>().ok())
            })
        })
    }) == Some(0)
}

use super::PhantomAgent;
use crate::protocol::AgentMetadata;

impl PhantomAgent {
    /// Collect Linux host metadata for `DEMON_INIT`.
    pub fn collect_metadata(&self) -> AgentMetadata {
        let (os_major, os_minor, os_build) = kernel_version();
        let (distro_id, distro_major, distro_minor) = distro_identity();
        AgentMetadata {
            hostname: read_trimmed("/etc/hostname").unwrap_or_else(|| String::from("unknown")),
            username: std::env::var("USER").unwrap_or_else(|_| String::from("unknown")),
            domain_name: domain_name(),
            internal_ip: local_ip(),
            process_path: std::env::current_exe()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            process_pid: std::process::id(),
            process_tid: thread_id(),
            process_ppid: parent_pid(),
            process_arch: if cfg!(target_arch = "x86_64") { 2 } else { 1 },
            elevated: is_elevated(),
            base_address: base_address(),
            os_major,
            os_minor,
            // 发行版编号与版本号借用 Windows 的两个字段，编码规则见
            // common::linux_distro；teamserver 侧据此拼出 Ubuntu22.04。
            os_product_type: distro_id,
            os_service_pack: linux_distro::encode_version(distro_major, distro_minor),
            os_build,
            os_arch: if cfg!(target_arch = "x86_64") { 9 } else { 0 },
            sleep_delay: (self.config.sleep_delay_ms + 500) / 1000,
            sleep_jitter: self.config.sleep_jitter,
            kill_date: self.config.kill_date.unwrap_or_default().max(0) as u64,
            working_hours: self.config.working_hours.unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_trimmed_trims_and_reads_file() {
        let path = std::env::temp_dir().join("phantom_metadata_read_trimmed_test");
        let _ = std::fs::write(&path, "  hello world \n");
        assert_eq!(read_trimmed(&path).as_deref(), Some("hello world"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_trimmed_missing_file_returns_none() {
        let path = std::env::temp_dir().join("phantom_metadata_no_such_file_xyz");
        let _ = std::fs::remove_file(&path);
        assert!(read_trimmed(&path).is_none());
    }

    #[test]
    fn domain_name_is_non_empty_on_linux() {
        let name = domain_name();
        assert!(!name.is_empty());
    }

    #[test]
    fn local_ip_is_non_loopback_placeholder() {
        let ip = local_ip();
        assert!(!ip.is_empty());
        assert_ne!(ip, "0.0.0.0");
        assert_ne!(ip, "::");
    }

    #[test]
    fn probe_local_ip_returns_none_for_unroutable_family() {
        // 绑定与目标地址族不一致时必须返回 None，而不是 panic 或空串。
        assert!(probe_local_ip("0.0.0.0:0", "[::1]:80").is_none());
    }

    #[test]
    fn thread_id_is_positive_in_test_process() {
        assert!(thread_id() > 0);
    }

    #[test]
    fn kernel_version_major_plausible_on_linux() {
        let (major, _, _) = kernel_version();
        assert!(major >= 4, "expected Linux kernel major >= 4, got {major}");
    }

    #[test]
    fn parent_pid_matches_status_ppid_line() {
        let ppid = parent_pid();
        let from_proc = read_trimmed("/proc/self/status")
            .and_then(|contents| {
                contents
                    .lines()
                    .find_map(|line| line.strip_prefix("PPid:\t"))
                    .and_then(|value| value.trim().parse::<u32>().ok())
            })
            .unwrap_or(0);
        assert_eq!(ppid, from_proc);
    }

    #[test]
    fn is_elevated_matches_status_uid_line() {
        let elevated = is_elevated();
        let from_proc = read_trimmed("/proc/self/status")
            .and_then(|contents| {
                contents.lines().find_map(|line| {
                    line.strip_prefix("Uid:\t").and_then(|value| {
                        value.split_whitespace().next().and_then(|first| first.parse::<u32>().ok())
                    })
                })
            })
            .map(|u| u == 0)
            .unwrap_or(false);
        assert_eq!(elevated, from_proc);
    }

    #[test]
    fn base_address_zero_or_plausible_user_mapping() {
        let addr = base_address();
        assert!(addr == 0 || (0x1000..0x0000_7fff_ffff_ffff).contains(&addr));
    }
    // ── 发行版解析（/etc/os-release） ───────────────────────

    #[test]
    fn parse_os_release_ubuntu_22_04() {
        let contents = "PRETTY_NAME=\"Ubuntu 22.04.4 LTS\"\nNAME=\"Ubuntu\"\nVERSION_ID=\"22.04\"\nID=ubuntu\nID_LIKE=debian\n";
        assert_eq!(parse_os_release(contents), (1, 22, 4));
    }

    #[test]
    fn parse_os_release_debian_12() {
        let contents =
            "PRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\nVERSION_ID=\"12\"\nID=debian\n";
        assert_eq!(parse_os_release(contents), (2, 12, 0));
    }

    #[test]
    fn parse_os_release_does_not_match_id_like() {
        // ID_LIKE 出现在 ID 之前，不能把 debian 当成发行版。
        let contents = "ID_LIKE=debian\nID=ubuntu\nVERSION_ID=\"20.04\"\n";
        assert_eq!(parse_os_release(contents), (1, 20, 4));
    }

    #[test]
    fn parse_os_release_unknown_distro_keeps_version() {
        let contents = "ID=plan9\nVERSION_ID=\"9\"\n";
        assert_eq!(parse_os_release(contents), (linux_distro::LINUX_DISTRO_UNKNOWN, 9, 0));
    }

    #[test]
    fn parse_os_release_missing_version_returns_zeroed_version() {
        assert_eq!(parse_os_release("ID=alpine\n"), (11, 0, 0));
    }

    #[test]
    fn parse_os_release_empty_input_is_unknown() {
        assert_eq!(parse_os_release(""), (0, 0, 0));
    }

    #[test]
    fn parse_os_release_handles_unquoted_values() {
        // 带空格的 "ID = nope" 不是合法 key，必须忽略；rocky 命中 9.3。
        let contents = "  ID = nope  \nID=rocky\nVERSION_ID=9.3\n";
        assert_eq!(parse_os_release(contents), (6, 9, 3));
    }

    // 只在 Linux 上跑：该用例需要真实的 /etc/os-release，Windows 主机没有此文件。
    #[cfg(target_os = "linux")]
    #[test]
    fn distro_identity_matches_parse_of_real_file() {
        let contents =
            std::fs::read_to_string("/etc/os-release").expect("Linux 上应当存在 /etc/os-release");
        assert_eq!(distro_identity(), parse_os_release(&contents));
    }
}
