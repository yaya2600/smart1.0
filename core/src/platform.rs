//! Shared helpers used by both the initial Demon INIT parser (`demon.rs`) and
//! the per-command dispatch handlers (`dispatch/`).

use red_cell_common::linux_distro;

/// Windows product-type constant: workstation SKU.
pub const VER_NT_WORKSTATION: u32 = 0x0000_0001;

/// Numeric constants for the Demon `process_arch` field.
pub const PROCESS_ARCH_X86: u32 = 1;
pub const PROCESS_ARCH_X64: u32 = 2;
pub const PROCESS_ARCH_IA64: u32 = 3;

/// Windows 11 的首个正式 build 号（21H2）。后续 22H2/23H2/24H2/25H2/26H2
/// 以及未来客户端版本都大于它，因此判定只用下界、不设上界。
///
/// 出处：Windows 11 21H2 的 NT 版本号为 10.0.22000。
pub const WIN11_MIN_BUILD: u32 = 22_000;

/// Windows Server 2016 的 build 号（14393）。
pub const WIN2016_SERVER_BUILD: u32 = 14_393;
/// Windows Server 2019 的 build 号（17763）。
pub const WIN2019_SERVER_BUILD: u32 = 17_763;
/// Windows Server 2022 的 build 号（20348）。
pub const WIN2022_SERVER_BUILD: u32 = 20_348;
/// Windows Server 2025 的 build 号（26100）。
pub const WIN2025_SERVER_BUILD: u32 = 26_100;

/// Return a human-readable Windows version string for the given OS fields.
///
/// 判定原则：
/// - 客户端版本用 build 下界判定，避免新版本（如 26H2 的 26300）掉进兜底分支
///   被误标成 Windows 10；
/// - Server 版本按 build 精确匹配，未收录的 build 直接显示 build 号，不再
///   冒充 Server 2016。
pub fn windows_version_label(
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
pub fn linux_version_label(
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
pub fn os_version_label(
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
pub fn basename(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned()
}

/// Map the Demon `process_arch` field to a human-readable architecture label.
pub fn process_arch_label(value: u32) -> &'static str {
    match value {
        PROCESS_ARCH_X64 => "x64",
        PROCESS_ARCH_X86 => "x86",
        PROCESS_ARCH_IA64 => "IA64",
        _ => "Unknown",
    }
}

/// Map the Windows `wProcessorArchitecture` field to a human-readable label.
pub fn windows_arch_label(value: u32) -> &'static str {
    match value {
        0 => "x86",
        9 => "x64/AMD64",
        5 => "ARM",
        12 => "ARM64",
        6 => "Itanium-based",
        _ => "Unknown",
    }
}
