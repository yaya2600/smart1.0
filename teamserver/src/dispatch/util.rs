//! Shared helpers used by both the initial Demon INIT parser (`demon.rs`) and
//! the per-command dispatch handlers (`dispatch/`).

use red_cell_common::linux_distro;

/// Windows product-type constant: workstation SKU.
pub(crate) const VER_NT_WORKSTATION: u32 = 0x0000_0001;

/// Numeric constants for the Demon `process_arch` field.
pub(crate) const PROCESS_ARCH_X86: u32 = 1;
pub(crate) const PROCESS_ARCH_X64: u32 = 2;
pub(crate) const PROCESS_ARCH_IA64: u32 = 3;

/// Windows 11 的首个正式 build 号（21H2）。后续 22H2/23H2/24H2/25H2/26H2
/// 以及未来客户端版本都大于它，因此判定只用下界、不设上界。
///
/// 出处：Windows 11 21H2 的 NT 版本号为 10.0.22000。
pub(crate) const WIN11_MIN_BUILD: u32 = 22_000;

/// Windows Server 2016 的 build 号（14393）。
pub(crate) const WIN2016_SERVER_BUILD: u32 = 14_393;
/// Windows Server 2019 的 build 号（17763）。
pub(crate) const WIN2019_SERVER_BUILD: u32 = 17_763;
/// Windows Server 2022 的 build 号（20348）。
pub(crate) const WIN2022_SERVER_BUILD: u32 = 20_348;
/// Windows Server 2025 的 build 号（26100）。
pub(crate) const WIN2025_SERVER_BUILD: u32 = 26_100;

/// Return a human-readable Windows version string for the given OS fields.
///
/// 判定原则：
/// - 客户端版本用 build 下界判定，避免新版本（如 26H2 的 26300）掉进兜底分支
///   被误标成 Windows 10；
/// - Server 版本按 build 精确匹配，未收录的 build 直接显示 build 号，不再
///   冒充 Server 2016。
pub(crate) fn windows_version_label(
    major: u32,
    minor: u32,
    product_type: u32,
    service_pack: u32,
    build: u32,
) -> String {
    // product_type 只有 0x0000_0001 表示工作站；其余值（含 0x2/0x3）都是
    // Server 系列，参数缺失时按 Server 处理与旧逻辑保持一致。
    let is_workstation = product_type == VER_NT_WORKSTATION;
    let mut version = if major == 10 && minor == 0 && is_workstation && build >= WIN11_MIN_BUILD {
        "Windows 11".to_owned()
    } else if major == 10 && minor == 0 && !is_workstation && build == WIN2022_SERVER_BUILD {
        "Windows 2022 Server 22H2".to_owned()
    } else if major == 10 && minor == 0 && !is_workstation && build == WIN2019_SERVER_BUILD {
        "Windows 2019 Server".to_owned()
    } else if major == 10 && minor == 0 && !is_workstation && build == WIN2025_SERVER_BUILD {
        "Windows 2025 Server".to_owned()
    } else if major == 10 && minor == 0 && !is_workstation && build == WIN2016_SERVER_BUILD {
        "Windows 2016 Server".to_owned()
    } else if major == 10 && minor == 0 && !is_workstation {
        // 未收录的 Server build：保留 build 号，方便运维一眼看出真实版本，
        // 也避免未来版本被错误归入某个旧版本。
        format!("Windows Server (build {build})")
    } else if major == 10 && minor == 0 {
        "Windows 10".to_owned()
    } else if major == 6 && minor == 3 && !is_workstation {
        "Windows Server 2012 R2".to_owned()
    } else if major == 6 && minor == 3 {
        "Windows 8.1".to_owned()
    } else if major == 6 && minor == 2 && !is_workstation {
        "Windows Server 2012".to_owned()
    } else if major == 6 && minor == 2 {
        "Windows 8".to_owned()
    } else if major == 6 && minor == 1 && !is_workstation {
        "Windows Server 2008 R2".to_owned()
    } else if major == 6 && minor == 1 {
        "Windows 7".to_owned()
    } else {
        "Unknown".to_owned()
    };

    if service_pack != 0 {
        version.push_str(" Service Pack ");
        version.push_str(&service_pack.to_string());
    }

    version
}

/// 生成 Linux agent 的版本标签，例如 `Ubuntu22.04(6.8.0)`。
///
/// 有发行版时括号里只放内核三元组，不再重复 `Linux`，保持界面紧凑；
/// 只有旧 agent（没有发行版信息）时才输出 `Linux 6.8.0`。
///
/// Phantom 复用 Demon 的 Windows OS 字段上报 Linux 信息，字段分工：
/// - `major.minor` + `build` → 内核三元组（major.minor.patch）；
/// - `product_type` → 发行版编号（见 `common::linux_distro`）；
/// - `service_pack` → 发行版版本号，带魔数标记（见 `linux_distro::encode_version`）。
///
/// 旧版 Phantom 与 Demon 都不会写发行版标记，此时退化成只显示内核版本，
/// 输出与升级前完全一致。patch 为 0 时也保留，避免 `6.8.0` 被显示成 `6.8`。
pub(crate) fn linux_version_label(
    major: u32,
    minor: u32,
    patch: u32,
    product_type: u32,
    service_pack: u32,
) -> String {
    let kernel =
        (major != 0 || minor != 0 || patch != 0).then(|| format!("{major}.{minor}.{patch}"));
    let distro =
        linux_distro::decode_version(service_pack).and_then(|(distro_major, distro_minor)| {
            linux_distro::format_version_label(product_type, distro_major, distro_minor)
        });

    match (distro, kernel) {
        (Some(distro), Some(kernel)) => format!("{distro}({kernel})"),
        (Some(distro), None) => distro,
        (None, Some(kernel)) => format!("Linux {kernel}"),
        (None, None) => "Linux".to_owned(),
    }
}

/// 统一判断 agent 上报的是 Windows 还是 POSIX 系统，并给出展示用版本标签
/// 与数据库里的 `os_build` 值。
///
/// INIT 与 CHECKIN 两条路径必须调用同一个函数，否则 agents 表会出现前后
/// 不一致的记录（Phantom 首次注册写成 Unknown，后续 checkin 才变成 Linux
/// 6.x）。判断依据是进程路径而不是版本号：Windows 路径形如 `C:\...`，
/// POSIX 路径一定以 `/` 开头；而 Linux 内核 6.1/6.3 恰好落在 Windows 7/8.1
/// 的版本区间，单看版本号必然误判。
///
/// POSIX 分支里 `product_type` / `service_pack` 不再有 Windows 语义，而是
/// 发行版编号与发行版版本号，解析规则见 `common::linux_distro`。
///
/// 返回 `(版本标签, os_build)`。POSIX agent 的 `os_build` 固定为 0：Linux
/// 内核 patch 号已经拼进版本标签，再写进 `os_build` 会和 Windows build 的
/// 语义冲突。
pub(crate) fn os_version_label(
    major: u32,
    minor: u32,
    product_type: u32,
    service_pack: u32,
    build: u32,
    process_path: &str,
) -> (String, u32) {
    if process_path.starts_with('/') {
        // Phantom 复用 Demon 的 Windows 字段上报 Linux 内核三元组：
        // major.minor.patch，其中 patch 存在 build 字段里。
        (linux_version_label(major, minor, build, product_type, service_pack), 0)
    } else {
        (windows_version_label(major, minor, product_type, service_pack, build), build)
    }
}
/// Strip the directory prefix from a Windows (or POSIX) path, returning only
/// the file name component.
pub(crate) fn basename(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned()
}

/// Map the Demon `process_arch` field to a human-readable architecture label.
pub(crate) fn process_arch_label(value: u32) -> &'static str {
    match value {
        PROCESS_ARCH_X64 => "x64",
        PROCESS_ARCH_X86 => "x86",
        PROCESS_ARCH_IA64 => "IA64",
        _ => "Unknown",
    }
}

/// Map the Windows `wProcessorArchitecture` field to a human-readable label.
pub(crate) fn windows_arch_label(value: u32) -> &'static str {
    match value {
        0 => "x86",
        9 => "x64/AMD64",
        5 => "ARM",
        12 => "ARM64",
        6 => "Itanium-based",
        _ => "Unknown",
    }
}

/// Map a Win32 error code to its symbolic constant name.
///
/// Returns `None` for codes not in the table; callers should fall back to the
/// numeric hex representation in that case.
pub(in crate::dispatch) fn win32_error_code_name(code: u32) -> Option<&'static str> {
    match code {
        // Generic system error codes
        2 => Some("ERROR_FILE_NOT_FOUND"),
        5 => Some("ERROR_ACCESS_DENIED"),
        6 => Some("ERROR_INVALID_HANDLE"),
        87 => Some("ERROR_INVALID_PARAMETER"),
        183 => Some("ERROR_ALREADY_EXISTS"),
        997 => Some("ERROR_IO_PENDING"),
        // GDI / windowing error codes (relevant to screenshot capture)
        1400 => Some("ERROR_INVALID_WINDOW_HANDLE"),
        1401 => Some("ERROR_INVALID_MENU_HANDLE"),
        1402 => Some("ERROR_INVALID_CURSOR_HANDLE"),
        1403 => Some("ERROR_INVALID_ACCEL_HANDLE"),
        1404 => Some("ERROR_INVALID_HOOK_HANDLE"),
        1406 => Some("ERROR_INVALID_DWP_HANDLE"),
        1424 => Some("ERROR_DC_NOT_FOUND"),
        1436 => Some("ERROR_INVALID_GW_COMMAND"),
        _ => None,
    }
}

/// Binary payload parser for Demon callback packets.
///
/// Reads length-prefixed blobs and fixed-width integers from a byte slice,
/// generating typed `CommandDispatchError::InvalidCallbackPayload` errors on
/// any truncation or encoding failure.
pub(in crate::dispatch) struct CallbackParser<'a> {
    bytes: &'a [u8],
    offset: usize,
    command_id: u32,
}

impl<'a> CallbackParser<'a> {
    pub(in crate::dispatch) fn new(bytes: &'a [u8], command_id: u32) -> Self {
        Self { bytes, offset: 0, command_id }
    }

    pub(in crate::dispatch) fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }

    pub(in crate::dispatch) fn read_u32(
        &mut self,
        context: &'static str,
    ) -> Result<u32, super::CommandDispatchError> {
        let remaining = self.bytes.len().saturating_sub(self.offset);
        if remaining < 4 {
            return Err(super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: expected 4 bytes, got {remaining}"),
            });
        }

        let raw: [u8; 4] = self.bytes[self.offset..self.offset + 4].try_into().map_err(|_| {
            super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: failed to read u32"),
            }
        })?;
        let endian = super::PAYLOAD_ENDIAN.try_with(|e| *e).unwrap_or(super::PayloadEndian::Le);
        let value = match endian {
            super::PayloadEndian::Le => u32::from_le_bytes(raw),
            super::PayloadEndian::Be => u32::from_be_bytes(raw),
        };
        self.offset += 4;
        Ok(value)
    }

    pub(in crate::dispatch) fn read_u64(
        &mut self,
        context: &'static str,
    ) -> Result<u64, super::CommandDispatchError> {
        let remaining = self.bytes.len().saturating_sub(self.offset);
        if remaining < 8 {
            return Err(super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: expected 8 bytes, got {remaining}"),
            });
        }

        let raw: [u8; 8] = self.bytes[self.offset..self.offset + 8].try_into().map_err(|_| {
            super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: failed to read u64"),
            }
        })?;
        let endian = super::PAYLOAD_ENDIAN.try_with(|e| *e).unwrap_or(super::PayloadEndian::Le);
        let value = match endian {
            super::PayloadEndian::Le => u64::from_le_bytes(raw),
            super::PayloadEndian::Be => u64::from_be_bytes(raw),
        };
        self.offset += 8;
        Ok(value)
    }

    pub(in crate::dispatch) fn read_bool(
        &mut self,
        context: &'static str,
    ) -> Result<bool, super::CommandDispatchError> {
        Ok(self.read_u32(context)? != 0)
    }

    pub(in crate::dispatch) fn read_bytes(
        &mut self,
        context: &'static str,
    ) -> Result<Vec<u8>, super::CommandDispatchError> {
        let len = usize::try_from(self.read_u32(context)?).map_err(|_| {
            super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: length overflow"),
            }
        })?;
        let remaining = self.bytes.len().saturating_sub(self.offset);
        if remaining < len {
            return Err(super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: expected {len} bytes, got {remaining}"),
            });
        }

        let value = self.bytes[self.offset..self.offset + len].to_vec();
        self.offset += len;
        Ok(value)
    }

    pub(in crate::dispatch) fn read_fixed_bytes(
        &mut self,
        len: usize,
        context: &'static str,
    ) -> Result<Vec<u8>, super::CommandDispatchError> {
        let remaining = self.bytes.len().saturating_sub(self.offset);
        if remaining < len {
            return Err(super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: expected {len} bytes, got {remaining}"),
            });
        }

        let value = self.bytes[self.offset..self.offset + len].to_vec();
        self.offset += len;
        Ok(value)
    }

    pub(in crate::dispatch) fn read_utf16(
        &mut self,
        context: &'static str,
    ) -> Result<String, super::CommandDispatchError> {
        let raw = self.read_bytes(context)?;
        if raw.len() % 2 != 0 {
            return Err(super::CommandDispatchError::InvalidCallbackPayload {
                command_id: self.command_id,
                message: format!("{context}: utf16 length must be even"),
            });
        }

        let words = raw
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect::<Vec<_>>();
        Ok(String::from_utf16_lossy(&words).trim_end_matches('\0').to_owned())
    }

    pub(in crate::dispatch) fn read_string(
        &mut self,
        context: &'static str,
    ) -> Result<String, super::CommandDispatchError> {
        let raw = self.read_bytes(context)?;
        Ok(String::from_utf8_lossy(&raw).trim_end_matches('\0').to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_empty_string() {
        assert_eq!(basename(""), "");
    }

    #[test]
    fn basename_bare_filename() {
        assert_eq!(basename("cmd.exe"), "cmd.exe");
    }

    #[test]
    fn basename_windows_backslash_path() {
        assert_eq!(basename("C:\\Windows\\system32\\cmd.exe"), "cmd.exe");
    }

    #[test]
    fn basename_posix_forward_slash_path() {
        assert_eq!(basename("/usr/bin/ls"), "ls");
    }

    #[test]
    fn basename_mixed_separators() {
        assert_eq!(basename("C:\\path/to\\file.exe"), "file.exe");
    }

    #[test]
    fn basename_trailing_separator() {
        assert_eq!(basename("C:\\Windows\\"), "");
    }

    #[test]
    fn basename_trailing_forward_slash() {
        assert_eq!(basename("/usr/bin/"), "");
    }

    #[test]
    fn basename_single_separator() {
        assert_eq!(basename("\\"), "");
    }

    #[test]
    fn basename_root_forward_slash() {
        assert_eq!(basename("/"), "");
    }

    /// Table-driven tests for `windows_version_label` covering every branch.
    ///
    /// Each entry is (major, minor, product_type, service_pack, build, expected).
    const VERSION_CASES: &[(u32, u32, u32, u32, u32, &str)] = &[
        // Windows Server 2022 22H2 — exact build 20348, non-workstation
        (10, 0, 3, 0, 20_348, "Windows 2022 Server 22H2"),
        // Windows Server 2019 — exact build 17763, non-workstation
        (10, 0, 3, 0, 17_763, "Windows 2019 Server"),
        // Windows Server 2025 — exact build 26100, non-workstation
        (10, 0, 3, 0, 26_100, "Windows 2025 Server"),
        // 未收录的 Server build 直接显示 build 号，不再冒充 2016
        (10, 0, 3, 0, 27_000, "Windows Server (build 27000)"),
        // Windows 11 — 工作站版本从 build 22000 起，不设上界
        (10, 0, VER_NT_WORKSTATION, 0, 22_000, "Windows 11"),
        (10, 0, VER_NT_WORKSTATION, 0, 22_621, "Windows 11"),
        (10, 0, VER_NT_WORKSTATION, 0, 22_300, "Windows 11"),
        (10, 0, VER_NT_WORKSTATION, 0, 22_622, "Windows 11"),
        (10, 0, VER_NT_WORKSTATION, 0, 26_100, "Windows 11"),
        (10, 0, VER_NT_WORKSTATION, 0, 26_300, "Windows 11"),
        // Windows 2016 Server — exact build 14393
        (10, 0, 3, 0, 14_393, "Windows 2016 Server"),
        // Windows 10 — workstation below the Win11 threshold
        (10, 0, VER_NT_WORKSTATION, 0, 19_045, "Windows 10"),
        (10, 0, VER_NT_WORKSTATION, 0, 21_999, "Windows 10"),
        // Windows Server 2012 R2
        (6, 3, 3, 0, 0, "Windows Server 2012 R2"),
        // Windows 8.1
        (6, 3, VER_NT_WORKSTATION, 0, 0, "Windows 8.1"),
        // Windows Server 2012
        (6, 2, 3, 0, 0, "Windows Server 2012"),
        // Windows 8
        (6, 2, VER_NT_WORKSTATION, 0, 0, "Windows 8"),
        // Windows Server 2008 R2
        (6, 1, 3, 0, 0, "Windows Server 2008 R2"),
        // Windows 7
        (6, 1, VER_NT_WORKSTATION, 0, 0, "Windows 7"),
        // Unknown fallback
        (5, 1, VER_NT_WORKSTATION, 0, 0, "Unknown"),
        (0, 0, 0, 0, 0, "Unknown"),
    ];

    #[test]
    fn windows_version_label_all_branches() {
        for &(major, minor, pt, sp, build, expected) in VERSION_CASES {
            let got = windows_version_label(major, minor, pt, sp, build);
            assert_eq!(
                got, expected,
                "windows_version_label({major}, {minor}, {pt}, {sp}, {build}) = {got:?}, expected {expected:?}"
            );
        }
    }

    #[test]
    fn windows_version_label_service_pack_appended() {
        let got = windows_version_label(6, 1, VER_NT_WORKSTATION, 2, 0);
        assert_eq!(got, "Windows 7 Service Pack 2");
    }

    #[test]
    fn windows_version_label_service_pack_zero_omitted() {
        let got = windows_version_label(6, 1, VER_NT_WORKSTATION, 0, 0);
        assert_eq!(got, "Windows 7");
        assert!(!got.contains("Service Pack"));
    }

    #[test]
    fn windows_version_label_service_pack_on_server() {
        let got = windows_version_label(6, 1, 3, 1, 0);
        assert_eq!(got, "Windows Server 2008 R2 Service Pack 1");
    }

    // ── os_version_label（INIT / CHECKIN 共用分流） ─────────────────

    #[test]
    fn os_version_label_windows_win11_26h2() {
        // 真机实测：Windows 11 26H2 build 26300，旧逻辑会掉进 Windows 10 兜底
        let (label, build) =
            os_version_label(10, 0, VER_NT_WORKSTATION, 0, 26_300, "C:\\Windows\\a.exe");
        assert_eq!(label, "Windows 11");
        assert_eq!(build, 26_300);
    }

    #[test]
    fn os_version_label_linux_kernel_6_1_0() {
        // 6.1 在 Windows 映射表里是 Windows 7，POSIX 路径必须优先判成 Linux
        let (label, build) = os_version_label(6, 1, 0, 0, 0, "/usr/local/bin/phantom");
        assert_eq!(label, "Linux 6.1.0");
        assert_eq!(build, 0);
    }

    #[test]
    fn os_version_label_linux_kernel_6_8_3() {
        let (label, build) = os_version_label(6, 8, 0, 0, 3, "/tmp/phantom-dom.elf");
        assert_eq!(label, "Linux 6.8.3");
        assert_eq!(build, 0);
    }

    #[test]
    fn os_version_label_linux_all_zero_fields() {
        // 老 Phantom 未上报内核版本时只显示 Linux，不写 0.0.0
        let (label, build) = os_version_label(0, 0, 0, 0, 0, "/opt/agent");
        assert_eq!(label, "Linux");
        assert_eq!(build, 0);
    }

    #[test]
    fn os_version_label_windows_server_keeps_build() {
        let (label, build) = os_version_label(10, 0, 3, 0, 20_348, "C:\\Windows\\b.exe");
        assert_eq!(label, "Windows 2022 Server 22H2");
        assert_eq!(build, 20_348);
    }

    #[test]
    fn windows_version_label_service_pack_on_unknown() {
        let got = windows_version_label(5, 1, VER_NT_WORKSTATION, 3, 0);
        assert_eq!(got, "Unknown Service Pack 3");
    }

    // ── Linux 发行版细分（Ubuntu / Debian / CentOS …） ──────────────

    #[test]
    fn os_version_label_linux_ubuntu_22_04() {
        let service_pack = linux_distro::encode_version(22, 4);
        let (label, build) = os_version_label(6, 8, 1, service_pack, 0, "/opt/agent");
        assert_eq!(label, "Ubuntu22.04(6.8.0)");
        assert_eq!(build, 0, "POSIX 不上报 Windows build");
    }

    #[test]
    fn os_version_label_linux_debian_12() {
        let service_pack = linux_distro::encode_version(12, 0);
        let (label, _) = os_version_label(6, 1, 2, service_pack, 0, "/usr/bin/phantom");
        assert_eq!(label, "Debian12(6.1.0)");
    }

    #[test]
    fn os_version_label_linux_centos_7_9() {
        let service_pack = linux_distro::encode_version(7, 9);
        let (label, _) = os_version_label(3, 10, 3, service_pack, 0, "/tmp/agent");
        assert_eq!(label, "CentOS7.9(3.10.0)");
    }

    #[test]
    fn os_version_label_linux_kali_year_version() {
        // Kali 用年份当版本号，14 位主版本空间必须装得下 2024。
        let service_pack = linux_distro::encode_version(2024, 1);
        let (label, _) = os_version_label(6, 6, 10, service_pack, 10, "/opt/kali");
        assert_eq!(label, "Kali2024.01(6.6.10)");
    }

    #[test]
    fn os_version_label_linux_alpine_without_kernel_version() {
        let service_pack = linux_distro::encode_version(3, 19);
        let (label, _) = os_version_label(0, 0, 11, service_pack, 0, "/tmp/agent");
        assert_eq!(label, "Alpine3.19", "没有内核版本时不显示空括号");
    }

    #[test]
    fn os_version_label_linux_unknown_distro_id_falls_back_to_kernel() {
        // 编号 0 = 没识别出发行版，只显示内核，不瞎猜名字。
        let service_pack = linux_distro::encode_version(12, 0);
        let (label, _) = os_version_label(6, 1, 0, service_pack, 0, "/tmp/agent");
        assert_eq!(label, "Linux 6.1.0");
    }

    #[test]
    fn os_version_label_linux_legacy_agent_without_tag() {
        // 旧版 Phantom / Demon 不带发行版标记，输出必须与升级前完全一致。
        let (label, _) = os_version_label(6, 8, 0, 0, 3, "/tmp/phantom-dom.elf");
        assert_eq!(label, "Linux 6.8.3");
    }

    #[test]
    fn os_version_label_windows_ignores_distro_encoding() {
        // Windows 分支不能把 service_pack 当成发行版标记来解。
        let (label, build) =
            os_version_label(10, 0, VER_NT_WORKSTATION, 1, 26_300, "C:\\Windows\\a.exe");
        assert_eq!(label, "Windows 11 Service Pack 1");
        assert_eq!(build, 26_300);
    }

    // ── process_arch_label ──────────────────────────────────────────

    #[test]
    fn process_arch_label_known_values() {
        assert_eq!(process_arch_label(PROCESS_ARCH_X86), "x86");
        assert_eq!(process_arch_label(PROCESS_ARCH_X64), "x64");
        assert_eq!(process_arch_label(PROCESS_ARCH_IA64), "IA64");
    }

    #[test]
    fn process_arch_label_unknown_fallback() {
        for value in [0, 4, 99, u32::MAX] {
            assert_eq!(
                process_arch_label(value),
                "Unknown",
                "process_arch_label({value}) should be Unknown"
            );
        }
    }

    // ── windows_arch_label ──────────────────────────────────────────

    const WINDOWS_ARCH_CASES: &[(u32, &str)] =
        &[(0, "x86"), (9, "x64/AMD64"), (5, "ARM"), (12, "ARM64"), (6, "Itanium-based")];

    #[test]
    fn windows_arch_label_known_values() {
        for &(value, expected) in WINDOWS_ARCH_CASES {
            assert_eq!(
                windows_arch_label(value),
                expected,
                "windows_arch_label({value}) = expected {expected:?}"
            );
        }
    }

    #[test]
    fn windows_arch_label_unknown_fallback() {
        for value in [1, 2, 3, 4, 7, 8, 10, 11, 99, u32::MAX] {
            assert_eq!(
                windows_arch_label(value),
                "Unknown",
                "windows_arch_label({value}) should be Unknown"
            );
        }
    }
}
