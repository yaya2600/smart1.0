//! Dispatch 专用工具：通用平台标签已搬入 `smartlink-core::platform`。
//! 本文件只保留 dispatch 内部使用的 Win32 错误码表与回调字节解析器。

pub use crate::platform::*;

/// Map a Win32 error code to its symbolic constant name.
///
/// Returns `None` for codes not in the table; callers should fall back to the
/// numeric hex representation in that case.
pub fn win32_error_code_name(code: u32) -> Option<&'static str> {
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

/// Windows 中文系统默认 OEM 代码页（代码页 936）的 WHATWG 编码标签。
///
/// Demon/Specter 的进程输出按原始字节回传，不做代码页转换（见
/// `agent/demon/src/core/Jobs.c` 的 `PackageAddBytes` 调用）。中文 Windows 上
/// `dir`、`whoami` 等命令的 stdout 是 GBK 字节，核心层若不按 OEM 代码页解码
/// 就会得到一串 U+FFFD。`gbk` 是 encoding_rs 对代码页 936 的规范标签
/// （`windows-936` 不在 WHATWG 标签表里）。其他区域代码页（如 437/932）
/// 后续再做成可配置项。
const WINDOWS_OEM_CHARSET: &str = "gbk";

/// 把 agent 回传的输出字节解码为 UTF-8 字符串。
///
/// 先做严格 UTF-8 解码：Phantom（Linux/macOS）以及 agent 自带的 UTF-8 分支
/// 完全不受影响；失败时按 [`WINDOWS_OEM_CHARSET`] 解码，覆盖中文 Windows 的
/// GBK 输出。极端情况下仍有坏字节时用替换符兜底，保证回调不会因编码失败中断。
pub fn decode_oem_bytes(raw: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(raw) {
        return text.to_owned();
    }
    let Some(encoding) = encoding_rs::Encoding::for_label(WINDOWS_OEM_CHARSET.as_bytes()) else {
        // 标签由 encoding_rs 内置表解析，查不到属于编译期配置错误；退化为损失解码。
        return String::from_utf8_lossy(raw).into_owned();
    };
    // 返回值第三项 `had_errors` 为真说明混入了无法映射的字节，解码结果已用替换符兜底，可直接使用；
    // 第二项是实际命中的编码（此处即 windows-936），无需再判断。
    let (decoded, _encoding, _had_errors) = encoding.decode(raw);
    decoded.into_owned()
}
/// Binary payload parser for Demon callback packets.
///
/// Reads length-prefixed blobs and fixed-width integers from a byte slice,
/// generating typed `CommandDispatchError::InvalidCallbackPayload` errors on
/// any truncation or encoding failure.
pub struct CallbackParser<'a> {
    bytes: &'a [u8],
    offset: usize,
    command_id: u32,
}

impl<'a> CallbackParser<'a> {
    pub fn new(bytes: &'a [u8], command_id: u32) -> Self {
        Self { bytes, offset: 0, command_id }
    }

    pub fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }

    pub fn read_u32(&mut self, context: &'static str) -> Result<u32, super::CommandDispatchError> {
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

    pub fn read_u64(&mut self, context: &'static str) -> Result<u64, super::CommandDispatchError> {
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

    pub fn read_bool(
        &mut self,
        context: &'static str,
    ) -> Result<bool, super::CommandDispatchError> {
        Ok(self.read_u32(context)? != 0)
    }

    pub fn read_bytes(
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

    pub fn read_fixed_bytes(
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

    pub fn read_utf16(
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
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect::<Vec<_>>();
        Ok(String::from_utf16_lossy(&words).trim_end_matches('\0').to_owned())
    }

    pub fn read_string(
        &mut self,
        context: &'static str,
    ) -> Result<String, super::CommandDispatchError> {
        let raw = self.read_bytes(context)?;
        Ok(String::from_utf8_lossy(&raw).trim_end_matches('\0').to_owned())
    }
    /// 读取长度前缀的输出字节，并按 Windows OEM 代码页容错解码。
    ///
    /// 用于进程输出、BOF 输出这类由 agent 原样回传本地代码页字节的通道；
    /// 协议里明确声明为 UTF-16LE 的文本请用 [`Self::read_utf16`]。
    pub fn read_oem_string(
        &mut self,
        context: &'static str,
    ) -> Result<String, super::CommandDispatchError> {
        let raw = self.read_bytes(context)?;
        Ok(decode_oem_bytes(&raw).trim_end_matches('\0').to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // 发行版编码器在 common 里，平台标签解析在 core 里；测试直接引用来源 crate。
    use red_cell_common::linux_distro;
    // ── decode_oem_bytes ────────────────────────────────────────────

    /// "中文.txt" 在中文 Windows（代码页 936）下的 GBK 字节。
    const GBK_ZHONGWEN_TXT: &[u8] = &[0xD6, 0xD0, 0xCE, 0xC4, b'.', b't', b'x', b't'];

    #[test]
    fn decode_oem_bytes_keeps_valid_utf8() {
        // UTF-8 中文必须原样通过，Phantom 等 UTF-8 agent 不受影响。
        assert_eq!(decode_oem_bytes("中文.txt".as_bytes()), "中文.txt");
        assert_eq!(decode_oem_bytes(b""), "");
    }

    #[test]
    fn decode_oem_bytes_decodes_gbk() {
        assert_eq!(decode_oem_bytes(GBK_ZHONGWEN_TXT), "中文.txt");
    }

    #[test]
    fn decode_oem_bytes_replaces_undecodable_bytes() {
        // 0xFF 在 GBK 与 UTF-8 里都非法；必须返回替换符而不是 panic。
        let text = decode_oem_bytes(&[0xFF, 0xFF]);
        assert!(!text.is_empty());
        assert!(text.chars().all(|ch| ch == '\u{FFFD}'), "got {text:?}");
    }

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
