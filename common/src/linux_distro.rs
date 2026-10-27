//! Linux 发行版标识的跨端共享编码。
//!
//! Phantom（Linux agent）与 teamserver 必须对「这是什么发行版、版本多少」
//! 使用完全一致的编号，否则同一台机器在 agents 表里会被显示成另一家的名字。
//! 两边都编译同一份 `red-cell-common`，所以编码表放在这里，谁也不用抄谁。
//!
//! 编码复用 Demon 协议原有的两个 Windows 字段，不新增字节、不改包结构：
//! - `os_product_type` → 发行版编号（[`LinuxDistro::id`]），0 表示未知；
//! - `os_service_pack` → [`LINUX_DISTRO_TAG`] 占高 4 位，主版本 14 位，次版本 14 位。
//!
//! 为什么用 `os_service_pack` 打标记：Demon 的 Windows agent 在该字段只写
//! Service Pack 号（0..=9 这种小整数），永远不会命中 0xA000_0000 这个量级，
//! 因此标记可以零成本区分「新版 Phantom 上报了发行版」与「旧版 agent 没报」。
//! `os_product_type` 不能当标记，因为旧版 Phantom 在该字段恒填 1，与 Windows
//! 工作站常量重合，无法自证字段是否有效。

/// 发行版编码的魔数标记：高 4 位固定为 `0xA`。
///
/// 为什么不是更长的标记：Kali 这类发行版用年份当版本号
/// （`VERSION_ID=2024.1`），8 位装不下 2024，必须给版本号留足位数。
/// Windows 的 Service Pack 号是 0..=9 的小整数，永远碰不到 0xA000_0000
/// 这个量级，所以高 4 位标记不会和真实 SP 号混淆。
pub const LINUX_DISTRO_TAG: u32 = 0xA000_0000;

/// 取出 `os_service_pack` 高 4 位（标记所在部分）的掩码。
pub const LINUX_DISTRO_TAG_MASK: u32 = 0xF000_0000;

/// 主版本号的位移：主版本占 bit27..14，次版本占 bit13..0。
pub const LINUX_DISTRO_MAJOR_SHIFT: u32 = 14;

/// 低 14 位的掩码，主版本取出后与次版本共用这一个掩码。
pub const LINUX_DISTRO_MINOR_MASK: u32 = 0x0000_3FFF;

/// 主版本号取值上限：14 位，可容纳 Kali 的年份式版本号。
pub const LINUX_DISTRO_MAJOR_MAX: u32 = 0x3FFF;

/// 次版本号取值上限：14 位。
pub const LINUX_DISTRO_MINOR_MAX: u32 = 0x3FFF;

/// 「未知发行版」编号，保留值，任何 `LinuxDistro` 都不会使用它。
pub const LINUX_DISTRO_UNKNOWN: u32 = 0;

/// 一条发行版描述记录。
pub struct LinuxDistro {
    /// 跨端传输用的编号，写入 `os_product_type` 字段；0 保留给「未知」。
    pub id: u32,
    /// `/etc/os-release` 中 `ID=` 的可接受取值，含常见别名
    /// （例如 openSUSE 在不同版本里写作 `opensuse`、`opensuse-leap`、
    /// `opensuse-tumbleweed`）。
    pub os_release_ids: &'static [&'static str],
    /// 界面上显示的发行版名称。
    pub display_name: &'static str,
    /// 次版本是否补齐两位。
    ///
    /// Ubuntu 系的 `VERSION_ID=22.04` 解析出来是 `(22, 4)`，显示时必须写成
    /// `22.04` 而不是 `22.4`；Debian 的 `12` 解析成 `(12, 0)`，显示 `12`
    /// 即可，补两位会变成 `12.00`。
    pub padded_minor: bool,
}

/// 已知发行版总表，顺序不代表优先级。
///
/// 新增发行版时只能追加编号，**不能改动已有编号**：编号会写进数据库，
/// 改号等于把历史记录改成另一个发行版。
pub static LINUX_DISTROS: &[LinuxDistro] = &[
    LinuxDistro { id: 1, os_release_ids: &["ubuntu"], display_name: "Ubuntu", padded_minor: true },
    LinuxDistro { id: 2, os_release_ids: &["debian"], display_name: "Debian", padded_minor: false },
    LinuxDistro { id: 3, os_release_ids: &["centos"], display_name: "CentOS", padded_minor: false },
    LinuxDistro { id: 4, os_release_ids: &["rhel"], display_name: "RHEL", padded_minor: false },
    LinuxDistro { id: 5, os_release_ids: &["fedora"], display_name: "Fedora", padded_minor: false },
    LinuxDistro {
        id: 6,
        os_release_ids: &["rocky"],
        display_name: "Rocky Linux",
        padded_minor: false,
    },
    LinuxDistro {
        id: 7,
        os_release_ids: &["almalinux"],
        display_name: "AlmaLinux",
        padded_minor: false,
    },
    LinuxDistro {
        id: 8,
        os_release_ids: &["arch", "archarm"],
        display_name: "Arch Linux",
        padded_minor: false,
    },
    LinuxDistro {
        id: 9,
        os_release_ids: &["opensuse", "opensuse-leap", "opensuse-tumbleweed", "sles"],
        display_name: "openSUSE",
        padded_minor: false,
    },
    LinuxDistro { id: 10, os_release_ids: &["kali"], display_name: "Kali", padded_minor: true },
    LinuxDistro {
        id: 11,
        os_release_ids: &["alpine"],
        display_name: "Alpine",
        padded_minor: false,
    },
    LinuxDistro {
        id: 12,
        os_release_ids: &["amzn"],
        display_name: "Amazon Linux",
        padded_minor: false,
    },
    LinuxDistro {
        id: 13,
        os_release_ids: &["linuxmint", "linux-mint"],
        display_name: "Linux Mint",
        padded_minor: true,
    },
    LinuxDistro { id: 14, os_release_ids: &["pop"], display_name: "Pop!_OS", padded_minor: true },
    LinuxDistro {
        id: 15,
        os_release_ids: &["manjaro", "manjaro-arm"],
        display_name: "Manjaro",
        padded_minor: false,
    },
    LinuxDistro {
        id: 16,
        os_release_ids: &["ol"],
        display_name: "Oracle Linux",
        padded_minor: false,
    },
    LinuxDistro {
        id: 17,
        os_release_ids: &["elementary"],
        display_name: "elementary OS",
        padded_minor: true,
    },
    LinuxDistro {
        id: 18,
        os_release_ids: &["zorin"],
        display_name: "Zorin OS",
        padded_minor: true,
    },
    LinuxDistro { id: 19, os_release_ids: &["deepin"], display_name: "deepin", padded_minor: true },
    LinuxDistro { id: 20, os_release_ids: &["uos"], display_name: "UOS", padded_minor: false },
    LinuxDistro {
        id: 21,
        os_release_ids: &["kylin", "neokylin"],
        display_name: "Kylin",
        padded_minor: false,
    },
    LinuxDistro {
        id: 22,
        os_release_ids: &["anolis"],
        display_name: "Anolis OS",
        padded_minor: false,
    },
    LinuxDistro {
        id: 23,
        os_release_ids: &["openeuler"],
        display_name: "openEuler",
        padded_minor: false,
    },
    LinuxDistro {
        id: 24,
        os_release_ids: &["tencentos"],
        display_name: "TencentOS",
        padded_minor: false,
    },
];

/// 按 `/etc/os-release` 的 `ID=` 取值查发行版。
///
/// 比较时忽略大小写并去掉首尾空白，调用方不必先自己归一化。
pub fn distro_from_os_release_id(os_release_id: &str) -> Option<&'static LinuxDistro> {
    let needle = os_release_id.trim();
    if needle.is_empty() {
        return None;
    }
    LINUX_DISTROS
        .iter()
        .find(|distro| distro.os_release_ids.iter().any(|alias| alias.eq_ignore_ascii_case(needle)))
}

/// 按传输编号查发行版；编号为 0 或未收录时返回 `None`。
pub fn distro_by_id(id: u32) -> Option<&'static LinuxDistro> {
    if id == LINUX_DISTRO_UNKNOWN {
        return None;
    }
    LINUX_DISTROS.iter().find(|distro| distro.id == id)
}

/// 把发行版主/次版本打包进 `os_service_pack`，并盖上标记。
///
/// 主/次版本各占 14 位（上限 16383），足以覆盖 Kali 的年份式版本号；
/// 超出上限的异常输入会被钳制，避免产生跨字段重叠的畸形编码。
pub fn encode_version(major: u32, minor: u32) -> u32 {
    let major = major.min(LINUX_DISTRO_MAJOR_MAX);
    let minor = minor.min(LINUX_DISTRO_MINOR_MAX);
    LINUX_DISTRO_TAG | (major << LINUX_DISTRO_MAJOR_SHIFT) | minor
}

/// 从 `os_service_pack` 解出发行版主/次版本。
///
/// 没有标记时返回 `None`，表示「这个 agent 没上报发行版」（旧版 Phantom
/// 或 Demon），调用方应回退到只显示内核版本。
pub fn decode_version(raw: u32) -> Option<(u32, u32)> {
    if raw & LINUX_DISTRO_TAG_MASK != LINUX_DISTRO_TAG {
        return None;
    }
    let major = (raw >> LINUX_DISTRO_MAJOR_SHIFT) & LINUX_DISTRO_MINOR_MASK;
    let minor = raw & LINUX_DISTRO_MINOR_MASK;
    Some((major, minor))
}

/// 生成展示用的发行版标签，例如 `Ubuntu 22.04`、`Debian 12`。
///
/// 返回 `None` 表示编号未知，调用方不应凭空编一个名字出来。
/// 版本号全为 0 时只返回发行版名（例如 `/etc/os-release` 缺 `VERSION_ID`）。
pub fn format_version_label(id: u32, major: u32, minor: u32) -> Option<String> {
    let distro = distro_by_id(id)?;
    if major == 0 && minor == 0 {
        return Some(distro.display_name.to_owned());
    }
    if distro.padded_minor {
        return Some(format!("{} {major}.{minor:02}", distro.display_name));
    }
    if minor == 0 {
        return Some(format!("{} {major}", distro.display_name));
    }
    Some(format!("{} {major}.{minor}", distro.display_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_id_lookup_is_case_insensitive_and_trimmed() {
        assert_eq!(distro_from_os_release_id(" ubuntu ").map(|d| d.id), Some(1));
        assert_eq!(distro_from_os_release_id("Debian").map(|d| d.id), Some(2));
    }

    #[test]
    fn os_release_id_lookup_handles_aliases() {
        assert_eq!(distro_from_os_release_id("opensuse-leap").map(|d| d.id), Some(9));
        assert_eq!(distro_from_os_release_id("opensuse-tumbleweed").map(|d| d.id), Some(9));
    }

    #[test]
    fn os_release_id_lookup_rejects_unknown_and_empty() {
        assert!(distro_from_os_release_id("not-a-distro").is_none());
        assert!(distro_from_os_release_id("   ").is_none());
    }

    #[test]
    fn distro_by_id_rejects_zero_and_unknown() {
        assert!(distro_by_id(LINUX_DISTRO_UNKNOWN).is_none());
        assert!(distro_by_id(9_999).is_none());
        assert_eq!(distro_by_id(1).map(|d| d.display_name), Some("Ubuntu"));
    }

    #[test]
    fn encode_decode_round_trip() {
        for (major, minor) in [(22, 4), (12, 0), (7, 9), (3, 19), (40, 0)] {
            let raw = encode_version(major, minor);
            assert_eq!(decode_version(raw), Some((major, minor)), "round trip {major}.{minor}");
        }
    }

    #[test]
    fn encode_version_sets_tag() {
        assert_eq!(encode_version(0, 0) & LINUX_DISTRO_TAG_MASK, LINUX_DISTRO_TAG);
    }

    #[test]
    fn encode_version_clamps_oversized_components() {
        assert_eq!(decode_version(encode_version(99_999, 99_999)), Some((16_383, 16_383)));
    }

    #[test]
    fn decode_version_rejects_windows_service_pack_values() {
        // Windows 的 SP 号是 0..=9 这种小整数，没有标记位。
        for sp in [0_u32, 1, 2, 3] {
            assert!(decode_version(sp).is_none(), "sp={sp} must not look like a distro tag");
        }
    }

    #[test]
    fn format_version_label_pads_ubuntu_style_minor() {
        assert_eq!(format_version_label(1, 22, 4).as_deref(), Some("Ubuntu 22.04"));
        assert_eq!(format_version_label(10, 2024, 1).as_deref(), Some("Kali 2024.01"));
    }

    #[test]
    fn format_version_label_omits_zero_minor_for_debian_style() {
        assert_eq!(format_version_label(2, 12, 0).as_deref(), Some("Debian 12"));
        assert_eq!(format_version_label(3, 7, 9).as_deref(), Some("CentOS 7.9"));
    }

    #[test]
    fn format_version_label_without_version_returns_name_only() {
        assert_eq!(format_version_label(11, 0, 0).as_deref(), Some("Alpine"));
    }

    #[test]
    fn format_version_label_rejects_unknown_id() {
        assert!(format_version_label(0, 1, 0).is_none());
        assert!(format_version_label(9_999, 1, 0).is_none());
    }

    #[test]
    fn distro_ids_are_unique_and_nonzero() {
        let mut seen = std::collections::HashSet::new();
        for distro in LINUX_DISTROS {
            assert_ne!(distro.id, LINUX_DISTRO_UNKNOWN, "0 是保留值");
            assert!(seen.insert(distro.id), "重复的发行版编号 {}", distro.id);
            assert!(!distro.os_release_ids.is_empty(), "{} 没有 os-release 别名", distro.id);
        }
    }
}
