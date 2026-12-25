//! 网络地址文本规范化（IPv4 / IPv6 / 域名）。
//!
//! 线上与配置里同时存在 `host:port`、URL authority、socket 绑定串等形态。
//! IPv6 字面量必须用方括号包住才能与端口区分；这里集中处理，避免各模块
//! 各自用 `rsplit_once(':')` 时把 `::1` 误切成 host=`:` + port=`1`。

use std::net::Ipv6Addr;

/// 去掉首尾空白，并在最外层是方括号时去掉方括号。
///
/// 只剥一层且不校验内容；调用方需要校验地址时再配合 [`format_url_host`]
/// 或 `IpAddr::parse`。非 IPv6 的方括号文本原样返回（便于调用方继续报错）。
pub fn strip_brackets(host: &str) -> &str {
    let trimmed = host.trim();
    if let Some(inner) = trimmed.strip_prefix('[')
        && let Some(inner) = inner.strip_suffix(']')
    {
        return inner;
    }
    trimmed
}

/// 把主机文本规范成 URL / `host:port` 可用的形式。
///
/// - IPv6 字面量（无论是否已带方括号）统一输出 `[addr]`；
/// - IPv4 与域名保持原样（去除首尾空白）；
/// - 其他带方括号的畸形文本保留原样，交给上层解析报错。
pub fn format_url_host(host: &str) -> String {
    let trimmed = host.trim();
    let inner = strip_brackets(trimmed);
    if inner.parse::<Ipv6Addr>().is_ok() {
        return format!("[{inner}]");
    }
    trimmed.to_owned()
}

/// 拼接 `host:port`，自动为 IPv6 字面量补方括号。
pub fn format_host_port(host: &str, port: u16) -> String {
    format!("{}:{port}", format_url_host(host))
}

/// 解析不带 scheme 的 authority（`host`、`host:port`、`[v6]`、`[v6]:port`）。
///
/// 返回 `(规范化主机, 可选端口)`：
/// - IPv6 主机统一返回带方括号的形式，例如 `[::1]`；
/// - 非数字端口、未闭合方括号、方括号内不是合法 IPv6 等情况返回 `None`；
/// - 裸 IPv6（无括号、无端口，如 `::1`）按整段主机接受并补方括号；
///   带端口的裸 IPv6 存在歧义，按非法处理，调用方必须使用 `[v6]:port`。
pub fn split_authority(authority: &str) -> Option<(String, Option<u16>)> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }

    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let inner = &rest[..end];
        if inner.parse::<Ipv6Addr>().is_err() {
            return None;
        }
        let tail = &rest[end + 1..];
        let port = if tail.is_empty() {
            None
        } else {
            let port_text = tail.strip_prefix(':')?;
            if port_text.is_empty() || !port_text.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            Some(port_text.parse::<u16>().ok()?)
        };
        return Some((format!("[{inner}]"), port));
    }

    // 裸 IPv6 字面量（无端口）也要能解析；端口必须写成 `[v6]:port`。
    if authority.parse::<Ipv6Addr>().is_ok() {
        return Some((format!("[{authority}]"), None));
    }

    match authority.rsplit_once(':') {
        Some((host, port_text)) => {
            if host.is_empty()
                || host.contains(':')
                || port_text.is_empty()
                || !port_text.chars().all(|c| c.is_ascii_digit())
            {
                return None;
            }
            Some((host.to_owned(), Some(port_text.parse::<u16>().ok()?)))
        }
        None => Some((authority.to_owned(), None)),
    }
}

/// 去掉主机配置项末尾可能带的端口，并把 IPv6 主机规范为方括号形式。
///
/// 用于回调 URL / payload 配置：`hosts` 里允许写 `example.com`、
/// `example.com:8443`、`[::1]` 或 `[::1]:8443`。
pub fn normalize_callback_host(raw: &str) -> Option<String> {
    split_authority(raw).map(|(host, _)| host)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn format_host_port_brackets_ipv6_literals() {
        assert_eq!(format_host_port("::", 2601), "[::]:2601");
        assert_eq!(format_host_port("[::]", 2601), "[::]:2601");
        assert_eq!(format_host_port("::1", 19200), "[::1]:19200");
        assert_eq!(format_host_port(" 2001:db8::1 ", 443), "[2001:db8::1]:443");
        assert_eq!(format_host_port("0.0.0.0", 80), "0.0.0.0:80");
        assert_eq!(format_host_port("example.com", 80), "example.com:80");
    }

    #[test]
    fn strip_brackets_and_format_url_host_roundtrip() {
        assert_eq!(strip_brackets("[::1]"), "::1");
        assert_eq!(strip_brackets("::1"), "::1");
        assert_eq!(format_url_host("::1"), "[::1]");
        assert_eq!(format_url_host("[2001:db8::1]"), "[2001:db8::1]");
        assert_eq!(format_url_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(format_url_host("agent.example"), "agent.example");
    }

    #[test]
    fn split_authority_handles_ipv4_ipv6_and_ports() {
        assert_eq!(split_authority("example.com:8443"), Some(("example.com".into(), Some(8443))));
        assert_eq!(split_authority("example.com"), Some(("example.com".into(), None)));
        assert_eq!(split_authority("[::1]:19100"), Some(("[::1]".into(), Some(19100))));
        assert_eq!(split_authority("[::1]"), Some(("[::1]".into(), None)));
        assert_eq!(split_authority("::1"), Some(("[::1]".into(), None)));
        assert_eq!(split_authority("2001:db8::1"), Some(("[2001:db8::1]".into(), None)));
    }

    #[test]
    fn split_authority_rejects_malformed_values() {
        assert_eq!(split_authority(""), None);
        assert_eq!(split_authority(":80"), None);
        assert_eq!(split_authority("host:notaport"), None);
        assert_eq!(split_authority("[::1]:notaport"), None);
        assert_eq!(split_authority("[::1"), None);
        assert_eq!(split_authority("[not-ipv6]:80"), None);
        assert_eq!(split_authority("::1:19100"), None);
        assert_eq!(split_authority("host:70000"), None);
    }

    #[test]
    fn normalize_callback_host_strips_ports_but_keeps_brackets() {
        assert_eq!(normalize_callback_host("example.com:8443").as_deref(), Some("example.com"));
        assert_eq!(normalize_callback_host("[::1]:8443").as_deref(), Some("[::1]"));
        assert_eq!(normalize_callback_host("::1").as_deref(), Some("[::1]"));
    }
}
