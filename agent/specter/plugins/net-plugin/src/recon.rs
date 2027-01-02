//! Read-only information collection helpers for the `recon` plugin.
//!
//! All probes are passive registry/service/version queries. They never patch,
//! disable, or poke security products. Findings are classified as `confirmed`,
//! `suspected`, or `not_detected` and always carry their source.

/// One classified recon finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// Category such as `antivirus`, `edr`, `firewall`, `proxy`, `system`, `software`.
    pub category: &'static str,
    /// Product or setting name.
    pub name: String,
    /// `confirmed`, `suspected`, or `not_detected` (or `unsupported`).
    pub confidence: &'static str,
    /// Evidence source, e.g. `SecurityCenter2`, `service`, `registry`.
    pub source: &'static str,
    /// Short human-readable value/detail.
    pub detail: String,
}

impl Finding {
    pub(crate) fn confirmed(
        category: &'static str,
        name: impl Into<String>,
        source: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self { category, name: name.into(), confidence: "confirmed", source, detail: detail.into() }
    }

    pub(crate) fn suspected(
        category: &'static str,
        name: impl Into<String>,
        source: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self { category, name: name.into(), confidence: "suspected", source, detail: detail.into() }
    }

    pub(crate) fn not_detected(
        category: &'static str,
        name: impl Into<String>,
        source: &'static str,
    ) -> Self {
        Self {
            category,
            name: name.into(),
            confidence: "not_detected",
            source,
            detail: String::new(),
        }
    }
}

pub(crate) const MAX_SOFTWARE: usize = 200;
pub(crate) const MAX_DETAIL_LEN: usize = 256;

pub(crate) fn truncate(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars().take(MAX_DETAIL_LEN) {
        out.push(ch);
    }
    out
}

/// Encode findings as a line-oriented UTF-8 report.
pub fn format_findings(findings: &[Finding]) -> Vec<u8> {
    let mut text = String::new();
    for item in findings {
        text.push_str(item.category);
        text.push('\t');
        text.push_str(item.confidence);
        text.push('\t');
        text.push_str(item.source);
        text.push('\t');
        text.push_str(&truncate(&item.name));
        text.push('\t');
        text.push_str(&truncate(&item.detail));
        text.push('\n');
    }
    text.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_findings_uses_classified_columns_and_truncates_detail() {
        let long = "x".repeat(MAX_DETAIL_LEN * 2);
        let findings = vec![
            Finding::confirmed("antivirus", "Defender", "SecurityCenter2", long),
            Finding::suspected("edr", "Example", "service", "service=example"),
            Finding::not_detected("proxy", "WinINET ProxyServer", "registry"),
        ];
        let text = String::from_utf8(format_findings(&findings)).expect("utf-8 report");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("antivirus\tconfirmed\tSecurityCenter2\tDefender\t"));
        assert_eq!(
            lines[0].chars().count(),
            "antivirus\tconfirmed\tSecurityCenter2\tDefender\t".chars().count() + MAX_DETAIL_LEN
        );
        assert_eq!(lines[1], "edr\tsuspected\tservice\tExample\tservice=example");
        assert_eq!(lines[2], "proxy\tnot_detected\tregistry\tWinINET ProxyServer\t");
    }

    #[cfg(windows)]
    #[test]
    fn live_recon_probes_do_not_panic_and_are_read_only() {
        let security = collect_security_products();
        let proxy = collect_proxy_and_filters();
        let system = collect_system_info();
        let software = collect_installed_software();
        assert!(!security.is_empty(), "security probe must always return findings");
        assert!(!proxy.is_empty(), "proxy probe must always return findings");
        assert!(!system.is_empty(), "system probe must always return findings");
        assert!(!software.is_empty(), "software probe must always return findings");
        assert!(software.len() <= MAX_SOFTWARE, "installed software must be capped");
        for finding in security.iter().chain(&proxy).chain(&system).chain(&software) {
            assert!(matches!(
                finding.confidence,
                "confirmed" | "suspected" | "not_detected" | "unsupported"
            ));
            assert!(!finding.source.is_empty(), "finding must carry a source");
        }
    }
}

/// Non-Windows platforms return an explicit unsupported finding.
#[cfg(not(windows))]
pub fn collect_security_products() -> Vec<Finding> {
    vec![Finding {
        category: "security",
        name: "Windows SecurityCenter2".into(),
        confidence: "unsupported",
        source: "platform",
        detail: "Windows-only read-only probe".into(),
    }]
}

#[cfg(not(windows))]
pub fn collect_proxy_and_filters() -> Vec<Finding> {
    vec![Finding {
        category: "proxy",
        name: "WinHTTP/WinINET/filter".into(),
        confidence: "unsupported",
        source: "platform",
        detail: "Windows-only read-only probe".into(),
    }]
}

#[cfg(not(windows))]
pub fn collect_system_info() -> Vec<Finding> {
    vec![Finding {
        category: "system",
        name: "hostname/os/arch/user".into(),
        confidence: "unsupported",
        source: "platform",
        detail: "Windows-only read-only probe".into(),
    }]
}

#[cfg(not(windows))]
pub fn collect_installed_software() -> Vec<Finding> {
    vec![Finding {
        category: "software",
        name: "Uninstall registry".into(),
        confidence: "unsupported",
        source: "platform",
        detail: "Windows-only read-only probe".into(),
    }]
}

/// Vendor/service hints used when SecurityCenter2 returns no registered products.
#[cfg(windows)]
const SECURITY_SERVICE_HINTS: &[(&str, &str, &str)] = &[
    ("WinDefend", "Microsoft Defender", "antivirus"),
    ("MsMpEng", "Microsoft Defender Engine", "antivirus"),
    ("SecurityHealthService", "Windows Security Health Service", "antivirus"),
    ("SentinelAgent", "SentinelOne", "edr"),
    ("SentinelStaticEngine", "SentinelOne Static Engine", "edr"),
    ("CrowdStrikeService", "CrowdStrike Falcon", "edr"),
    ("csagent", "CrowdStrike Falcon Sensor", "edr"),
    ("CbDefense", "Carbon Black", "edr"),
    ("DarktraceAgent", "Darktrace", "edr"),
    ("cybereason", "Cybereason", "edr"),
    ("elastic-agent", "Elastic Agent", "edr"),
    ("MsSense", "Microsoft Defender for Endpoint", "edr"),
    ("Sysmon64", "Sysmon", "telemetry"),
    ("ekrn", "ESET Endpoint", "antivirus"),
    ("AVP", "Kaspersky", "antivirus"),
    ("avastsvc", "Avast", "antivirus"),
    ("avgnsa", "AVG", "antivirus"),
    ("SophosEndpointService", "Sophos", "antivirus"),
    ("McAfeeFramework", "McAfee", "antivirus"),
    ("titanhq", "360 Total Security", "antivirus"),
    ("HipsMain", "Huorong", "antivirus"),
];

#[cfg(windows)]
const FILTER_SERVICE_HINTS: &[(&str, &str)] = &[
    ("WFP", "Windows Filtering Platform"),
    ("mpssvc", "Windows Defender Firewall"),
    ("netfilter", "Network filter driver"),
    ("npcap", "Npcap / WinPcap"),
    ("wireshark", "Wireshark"),
    ("proxifier", "Proxifier"),
    ("fiddler", "Fiddler"),
    ("mitmproxy", "mitmproxy"),
];

#[cfg(windows)]
fn reg_string(
    base: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value: &str,
) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        KEY_READ, REG_EXPAND_SZ, REG_SZ, RegOpenKeyExW, RegQueryValueExW,
    };

    let key_path: Vec<u16> =
        std::ffi::OsStr::new(subkey).encode_wide().chain(std::iter::once(0)).collect();
    let value_name: Vec<u16> =
        std::ffi::OsStr::new(value).encode_wide().chain(std::iter::once(0)).collect();
    let mut handle: windows_sys::Win32::System::Registry::HKEY = std::ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(base, key_path.as_ptr(), 0, KEY_READ, &mut handle) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut kind = 0u32;
    let mut size = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            handle,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS
        || (kind != REG_SZ && kind != REG_EXPAND_SZ)
        || size == 0
        || size > 8192
    {
        unsafe { windows_sys::Win32::System::Registry::RegCloseKey(handle) };
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    let status = unsafe {
        RegQueryValueExW(
            handle,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            buffer.as_mut_ptr(),
            &mut size,
        )
    };
    unsafe { windows_sys::Win32::System::Registry::RegCloseKey(handle) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let units = (size as usize / 2).min(buffer.len() / 2);
    let words: Vec<u16> = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .take(units)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Some(String::from_utf16_lossy(&words).trim_end_matches('\0').to_string())
}

#[cfg(windows)]
fn reg_subkeys(
    base: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    limit: usize,
) -> Vec<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    };

    let key_path: Vec<u16> =
        std::ffi::OsStr::new(subkey).encode_wide().chain(std::iter::once(0)).collect();
    let mut handle: windows_sys::Win32::System::Registry::HKEY = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(base, key_path.as_ptr(), 0, KEY_READ, &mut handle) } != ERROR_SUCCESS
    {
        return Vec::new();
    }
    let mut results = Vec::new();
    let mut index = 0u32;
    while results.len() < limit {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                handle,
                index,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            break;
        }
        results.push(String::from_utf16_lossy(&name[..len as usize]));
        index += 1;
    }
    unsafe { RegCloseKey(handle) };
    results
}

/// Read-only SecurityCenter2 + service-hint security product inventory.
#[cfg(windows)]
pub fn collect_security_products() -> Vec<Finding> {
    use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;

    let mut findings = Vec::new();
    let sc_classes = [
        ("AntiVirusProduct", "antivirus"),
        ("AntiSpywareProduct", "antispyware"),
        ("FirewallProduct", "firewall"),
    ];
    for (class, category) in sc_classes {
        let path =
            format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Security Center\\{class}");
        let subkeys = reg_subkeys(HKEY_LOCAL_MACHINE, &path, 16);
        if subkeys.is_empty() {
            findings.push(Finding::not_detected(category, class, "SecurityCenter2"));
            continue;
        }
        for instance in subkeys {
            let key = format!("{path}\\{instance}");
            let display = reg_string(HKEY_LOCAL_MACHINE, &key, "displayName")
                .unwrap_or_else(|| instance.clone());
            let state = reg_string(HKEY_LOCAL_MACHINE, &key, "productState").unwrap_or_default();
            findings.push(Finding::confirmed(
                category,
                display,
                "SecurityCenter2",
                format!("productState={state}"),
            ));
        }
    }

    let mut matched_services = 0usize;
    for &(service, label, category) in SECURITY_SERVICE_HINTS {
        let key = format!("SYSTEM\\CurrentControlSet\\Services\\{service}");
        let image = reg_string(HKEY_LOCAL_MACHINE, &key, "ImagePath");
        if image.is_some() {
            matched_services += 1;
            findings.push(Finding::suspected(
                category,
                label,
                "service",
                format!("service={service}"),
            ));
        }
    }

    // Defender-specific passive status check (no configuration changes).
    let defender_key = "SOFTWARE\\Microsoft\\Windows Defender";
    if reg_string(HKEY_LOCAL_MACHINE, defender_key, "DisableAntiSpyware").is_some() {
        findings.push(Finding::confirmed(
            "antivirus",
            "Microsoft Defender",
            "registry",
            "DisableAntiSpyware policy present",
        ));
    }
    if matched_services == 0 && findings.iter().all(|item| item.confidence != "confirmed") {
        findings.push(Finding::not_detected(
            "security",
            "known security products",
            "service+SecurityCenter2",
        ));
    }
    findings
}

/// Read-only proxy and network filter hints.
#[cfg(windows)]
pub fn collect_proxy_and_filters() -> Vec<Finding> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let mut findings = Vec::new();
    let wininet = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
    if let Some(proxy) = reg_string(HKEY_CURRENT_USER, wininet, "ProxyServer") {
        let enabled = reg_string(HKEY_CURRENT_USER, wininet, "ProxyEnable").unwrap_or_default();
        findings.push(Finding::confirmed(
            "proxy",
            "WinINET ProxyServer",
            "registry",
            format!("ProxyEnable={enabled}; {proxy}"),
        ));
    } else {
        findings.push(Finding::not_detected("proxy", "WinINET ProxyServer", "registry"));
    }

    let winhttp = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\WebPrimitives";
    if let Some(proxy) = reg_string(HKEY_LOCAL_MACHINE, winhttp, "DefaultConnectionSettings") {
        findings.push(Finding::suspected(
            "proxy",
            "WinHTTP settings",
            "registry",
            format!("{} bytes", proxy.len()),
        ));
    }

    let mut filter_hits = 0usize;
    for &(service, label) in FILTER_SERVICE_HINTS {
        let key = format!("SYSTEM\\CurrentControlSet\\Services\\{service}");
        if reg_string(HKEY_LOCAL_MACHINE, &key, "ImagePath").is_some() {
            filter_hits += 1;
            findings.push(Finding::suspected(
                "filter",
                label,
                "service",
                format!("service={service}"),
            ));
        }
    }
    if filter_hits == 0 {
        findings.push(Finding::not_detected("filter", "known capture/filter services", "service"));
    }
    findings
}

/// Passive OS, hostname, domain, user and uptime information.
#[cfg(windows)]
pub fn collect_system_info() -> Vec<Finding> {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNameDnsDomain, ComputerNameDnsHostname, GetComputerNameExW, GetTickCount64,
    };

    let mut findings = Vec::new();
    let mut host_size = 256u32;
    let mut host = vec![0u16; host_size as usize];
    let ok =
        unsafe { GetComputerNameExW(ComputerNameDnsHostname, host.as_mut_ptr(), &mut host_size) };
    let hostname =
        if ok != 0 { String::from_utf16_lossy(&host[..host_size as usize]) } else { String::new() };
    findings.push(Finding::confirmed("system", "hostname", "GetComputerNameExW", hostname));
    let mut domain_size = 256u32;
    let mut domain = vec![0u16; domain_size as usize];
    let ok =
        unsafe { GetComputerNameExW(ComputerNameDnsDomain, domain.as_mut_ptr(), &mut domain_size) };
    let domain_text = if ok != 0 {
        String::from_utf16_lossy(&domain[..domain_size as usize])
    } else {
        String::new()
    };
    findings.push(Finding::confirmed(
        "system",
        "domain/workgroup",
        "GetComputerNameExW",
        if domain_text.is_empty() { "WORKGROUP (or unjoined)".into() } else { domain_text },
    ));

    let arch = if std::env::consts::ARCH == "x86_64" { "x86_64" } else { std::env::consts::ARCH };
    findings.push(Finding::confirmed("system", "architecture", "compile-time", arch));
    let user = std::env::var("USERNAME").unwrap_or_default();
    findings.push(Finding::confirmed("system", "current user", "env", user));
    let os = std::env::var("OS").unwrap_or_else(|_| "Windows".into());
    findings.push(Finding::confirmed("system", "os", "env", os));
    let uptime_secs = unsafe { GetTickCount64() / 1000 };
    findings.push(Finding::confirmed(
        "system",
        "uptime",
        "GetTickCount64",
        format!("{uptime_secs}s"),
    ));
    let _ = domain_size;
    findings
}

/// Passive installed-software inventory from Uninstall registry keys.
#[cfg(windows)]
pub fn collect_installed_software() -> Vec<Finding> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, HKEY_USERS};

    let roots = [
        (HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
        (
            HKEY_LOCAL_MACHINE,
            "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
        (HKEY_USERS, ".DEFAULT\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
    ];
    let mut findings = Vec::new();
    for (root, path) in roots {
        for key_name in reg_subkeys(root, path, MAX_SOFTWARE) {
            if key_name.starts_with('{') && key_name.ends_with('}') {
                continue;
            }
            let full = format!("{path}\\{key_name}");
            let Some(display) = reg_string(root, &full, "DisplayName") else {
                continue;
            };
            if display.trim().is_empty() {
                continue;
            }
            let version = reg_string(root, &full, "DisplayVersion").unwrap_or_default();
            findings.push(Finding::confirmed("software", display, "Uninstall registry", version));
            if findings.len() >= MAX_SOFTWARE {
                return findings;
            }
        }
    }
    if findings.is_empty() {
        findings.push(Finding::not_detected(
            "software",
            "installed software",
            "Uninstall registry",
        ));
    }
    findings
}
