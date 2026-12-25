//! 屏幕流 UDP 中继：绑定地址解析、对外公告登记与带退避的常驻重启。
//!
//! 屏幕流走独立 UDP socket，与 HTTP listener 分离：大帧不会抢占控制消息的带宽预算。
//! 这里的解析函数对非法配置只告警并回退默认值，绝不因为一个地址写错就让整机启动失败。

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use smartlink_core::agents::AgentRegistry;
use smartlink_core::database::Database;
use smartlink_core::screen_udp::{
    DEFAULT_SCREEN_UDP_PORT, KcpDataPlane, RegistryScreenKeys, ScreenUdpServer,
    init_screen_udp_advertisement, set_screen_udp_advertised_port,
};
use smartlink_core::shutdown::ShutdownController;
use tracing::warn;

/// 屏幕流 UDP 中继重启的最小退避间隔。
const SCREEN_UDP_RESTART_BACKOFF_MIN: Duration = Duration::from_secs(2);

/// 屏幕流 UDP 中继重启的退避上限：端口长期被占用时既不放弃恢复，也不刷爆日志。
const SCREEN_UDP_RESTART_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// 判定「一次运行足够稳定」的连续在线时长；超过后故障按偶发处理，退避归零重启。
const SCREEN_UDP_RESTART_STABLE_UPTIME: Duration = Duration::from_secs(60);

/// 屏幕流 UDP 重启退避的翻倍因子。
const SCREEN_UDP_BACKOFF_MULTIPLIER: u32 = 2;

/// 屏幕流 UDP 绑定地址的环境变量名，取值形如 「0.0.0.0:2601」。
const SCREEN_UDP_BIND_ENV: &str = "SCREEN_UDP_BIND";

/// 屏幕流 UDP 对外公告主机的环境变量名；空值等同于未设置。
const SCREEN_UDP_ADVERTISE_HOST_ENV: &str = "SCREEN_UDP_ADVERTISE_HOST";

/// 屏幕流 UDP 默认绑定 IPv6 通配地址 `::`（双栈，同时接受 IPv4 映射连接）。
const SCREEN_UDP_DEFAULT_IP: Ipv6Addr = Ipv6Addr::UNSPECIFIED;

/// 屏幕流 UDP 绑定地址的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScreenUdpBindOutcome {
    /// 最终采用的绑定地址。
    pub(super) addr: SocketAddr,
    /// 是否因输入非法而回退到默认地址（供调用方决定打不打 warn）。
    pub(super) used_fallback: bool,
}

/// 构造默认绑定地址：全部网卡 + 默认端口。
fn default_screen_udp_bind() -> SocketAddr {
    SocketAddr::new(IpAddr::V6(SCREEN_UDP_DEFAULT_IP), DEFAULT_SCREEN_UDP_PORT)
}

/// 解析 「IP:PORT」 形式的屏幕流 UDP 绑定地址。
///
/// 纯函数：不读环境变量、不打日志，只报告结果与是否发生回退，
/// 便于单元测试覆盖「未设置 / 合法 / 非法 / 空串」四条分支。
pub(super) fn parse_screen_udp_bind(raw: Option<&str>) -> ScreenUdpBindOutcome {
    let default_addr = default_screen_udp_bind();
    match raw.map(str::trim) {
        None => ScreenUdpBindOutcome { addr: default_addr, used_fallback: false },
        Some(value) => match value.parse::<SocketAddr>() {
            Ok(addr) => ScreenUdpBindOutcome { addr, used_fallback: false },
            Err(_) => match parse_bare_ipv6_socket(value) {
                Some(addr) => ScreenUdpBindOutcome { addr, used_fallback: false },
                None => ScreenUdpBindOutcome { addr: default_addr, used_fallback: true },
            },
        },
    }
}

/// 兼容不带方括号的 IPv6 绑定串（如 `::1:2601` / `:::2601`）。
///
/// 标准写法仍是 `[::1]:2601`；这里只在标准 `SocketAddr` 解析失败后兜底，
/// 把最后一个冒号之后当端口、之前当 IPv6 地址。
fn parse_bare_ipv6_socket(value: &str) -> Option<SocketAddr> {
    let (host, port_text) = value.rsplit_once(':')?;
    let host = host.trim_matches(|c| c == '[' || c == ']');
    let ip: Ipv6Addr = host.parse().ok()?;
    let port: u16 = port_text.parse().ok()?;
    Some(SocketAddr::new(IpAddr::V6(ip), port))
}

/// 解析最终使用的屏幕流 UDP 绑定地址。
///
/// 优先级：显式参数 > 环境变量 SCREEN_UDP_BIND > 默认全部网卡 + 默认端口。
/// 非法值只记 warn 并回退默认，绝不 panic、也不让启动失败。
fn resolve_screen_udp_bind(explicit: Option<&str>) -> SocketAddr {
    let env_value = std::env::var(SCREEN_UDP_BIND_ENV).ok();
    let raw = explicit.or(env_value.as_deref());
    let outcome = parse_screen_udp_bind(raw);
    if outcome.used_fallback {
        warn!(
            value = %raw.unwrap_or_default(),
            default = %outcome.addr,
            "屏幕 UDP 绑定地址非法，已回退默认值"
        );
    }
    outcome.addr
}

/// 解析最终使用的屏幕流 UDP 公告主机。
///
/// 优先级：显式参数 > 环境变量 SCREEN_UDP_ADVERTISE_HOST > 空串。
/// 空串表示 UI 复用当前连接主机名。
fn resolve_screen_udp_advertise_host(explicit: Option<&str>) -> String {
    let env_value = std::env::var(SCREEN_UDP_ADVERTISE_HOST_ENV).ok();
    match explicit.or(env_value.as_deref()).map(str::trim) {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => String::new(),
    }
}

/// 在后台任务里启动屏幕流 UDP 中继，失败时按退避策略重试。
///
/// 中继异常不向上传播：屏幕流是可选能力，它的故障不应中断核心主流程。
pub(super) fn spawn_screen_udp(
    database: &Database,
    agents: &AgentRegistry,
    shutdown: &ShutdownController,
    bind: Option<&str>,
    advertise_host: Option<&str>,
    data_plane: KcpDataPlane,
) {
    let screen_keys = RegistryScreenKeys::new(database.clone(), agents.clone());
    let screen_shutdown = shutdown.clone();
    let screen_addr = resolve_screen_udp_bind(bind);
    let advertise_host = resolve_screen_udp_advertise_host(advertise_host);
    // 先按配置登记公告；绑定成功后若端口是 0，再用系统分配的真实端口覆盖。
    init_screen_udp_advertisement(screen_addr.port(), advertise_host);
    tokio::spawn(async move {
        let mut restart_backoff = SCREEN_UDP_RESTART_BACKOFF_MIN;
        while !screen_shutdown.is_shutting_down() {
            let session_started = std::time::Instant::now();
            match ScreenUdpServer::bind_with_data_plane(
                screen_addr,
                screen_keys.clone(),
                screen_shutdown.clone(),
                data_plane.clone(),
            )
            .await
            {
                Ok(server) => {
                    match server.local_addr() {
                        Ok(local) => set_screen_udp_advertised_port(local.port()),
                        Err(error) => {
                            warn!(%error, "屏幕 UDP 已绑定但无法读取本地端口");
                        }
                    }
                    if let Err(error) = server.run().await {
                        warn!(%error, "屏幕 UDP 服务因错误退出");
                    }
                }
                Err(error) => {
                    warn!(%error, %screen_addr, "屏幕 UDP 绑定失败");
                }
            }
            if screen_shutdown.is_shutting_down() {
                break;
            }
            // 稳定运行过一段时间后再出事（例如对端重启）属于偶发故障，
            // 退避从头开始；连续失败则保持翻倍，避免空转刷日志。
            if session_started.elapsed() >= SCREEN_UDP_RESTART_STABLE_UPTIME {
                restart_backoff = SCREEN_UDP_RESTART_BACKOFF_MIN;
            }
            warn!(retry_in_ms = restart_backoff.as_millis(), "屏幕 UDP 服务将在退避后重启");
            tokio::time::sleep(restart_backoff).await;
            restart_backoff = (restart_backoff * SCREEN_UDP_BACKOFF_MULTIPLIER)
                .min(SCREEN_UDP_RESTART_BACKOFF_MAX);
        }
    });
}
