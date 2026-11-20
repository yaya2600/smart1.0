use super::super::AgentRegistry;
use super::super::query::{AgentKind, classify_agent};
use super::{sample_agent, test_database};
use crate::database::TeamserverError;

#[tokio::test]
async fn list_active_filters_dead_agents() -> Result<(), TeamserverError> {
    let registry = AgentRegistry::new(test_database().await?);
    let alive = sample_agent(0x1000_0003);
    let mut dead = sample_agent(0x1000_0004);
    dead.active = false;
    dead.reason = "lost".to_owned();

    registry.insert(alive.clone()).await?;
    registry.insert(dead).await?;

    assert_eq!(registry.list_active().await, vec![alive]);
    Ok(())
}

#[tokio::test]
async fn list_returns_active_and_inactive_agents() -> Result<(), TeamserverError> {
    let registry = AgentRegistry::new(test_database().await?);
    let alive = sample_agent(0x1000_0001);
    let mut dead = sample_agent(0x1000_0002);
    dead.active = false;
    dead.reason = "operator requested exit".to_owned();

    registry.insert(dead.clone()).await?;
    registry.insert(alive.clone()).await?;

    assert_eq!(registry.list().await, vec![alive, dead]);
    Ok(())
}

#[tokio::test]
async fn list_with_listeners_pairs_agents_with_correct_listener() -> Result<(), TeamserverError> {
    let registry = AgentRegistry::new(test_database().await?);

    let agent_a = sample_agent(0x1000_0003);
    let agent_b = sample_agent(0x1000_0001);
    let agent_c = sample_agent(0x1000_0002);

    registry.insert_with_listener(agent_a.clone(), "https-443").await?;
    registry.insert_with_listener(agent_b.clone(), "smb-pipe").await?;
    registry.insert_with_listener(agent_c.clone(), "https-443").await?;

    let result = registry.list_with_listeners().await;

    assert_eq!(result.len(), 3);
    // Results must be sorted by agent_id ascending.
    assert_eq!(result[0], (agent_b, "smb-pipe".to_owned()));
    assert_eq!(result[1], (agent_c, "https-443".to_owned()));
    assert_eq!(result[2], (agent_a, "https-443".to_owned()));
    Ok(())
}

#[tokio::test]
async fn list_with_listeners_empty_registry() -> Result<(), TeamserverError> {
    let registry = AgentRegistry::new(test_database().await?);
    let result = registry.list_with_listeners().await;
    assert!(result.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// classify_agent：界面家族判定
// ---------------------------------------------------------------------------

/// Linux 路径 + 单调 CTR + 无 archon_magic，且没有 ECDH 会话。
///
/// 这是 `profiles/phantom-test.yaotl`（`LegacyMode` + `AllowLegacyCtr`）下
/// Phantom 的真实注册形态：不写 `ts_ecdh_sessions`，`legacy_ctr = 0`。
/// 修复前会被判成 Archon，导致界面显示错误的家族。
#[test]
fn classify_agent_marks_linux_monotonic_ctr_agent_as_phantom() {
    let mut agent = sample_agent(0x2000_0001);
    agent.process_name = "phantom-zig".to_owned();
    agent.process_path = "/tmp/rc-test/phantom-zig".to_owned();
    agent.archon_magic = None;

    assert_eq!(classify_agent(&agent, false, false), AgentKind::Phantom);
}

/// Windows 路径 + 单调 CTR + 无 archon_magic：沿用原来的 Archon 判定。
#[test]
fn classify_agent_keeps_windows_monotonic_ctr_agent_as_archon() {
    let mut agent = sample_agent(0x2000_0002);
    agent.process_path = "C:\\Windows\\Temp\\archon.exe".to_owned();
    agent.archon_magic = None;

    assert_eq!(classify_agent(&agent, false, false), AgentKind::Archon);
}

/// 带 archon_magic 的记录优先级最高，即使跑在 Linux 路径下也算 Archon。
#[test]
fn classify_agent_prefers_archon_magic() {
    let mut agent = sample_agent(0x2000_0003);
    agent.process_path = "/opt/pivot/archon".to_owned();
    agent.archon_magic = Some(0x4152_4348);

    assert_eq!(classify_agent(&agent, true, false), AgentKind::Archon);
}

/// ECDH 传输下按路径区分 Phantom（Linux）与 Specter（Windows）。
#[test]
fn classify_agent_splits_ecdh_agents_by_platform_path() {
    let mut linux_agent = sample_agent(0x2000_0004);
    linux_agent.process_path = "/usr/local/bin/phantom".to_owned();
    let mut windows_agent = sample_agent(0x2000_0005);
    windows_agent.process_path = "C:\\Users\\Public\\specter.exe".to_owned();

    assert_eq!(classify_agent(&linux_agent, false, true), AgentKind::Phantom);
    assert_eq!(classify_agent(&windows_agent, false, true), AgentKind::Specter);
}

/// legacy CTR（每次重置 IV）且没有其它标记时是 Demon。
#[test]
fn classify_agent_falls_back_to_demon_for_legacy_ctr() {
    let mut agent = sample_agent(0x2000_0006);
    agent.process_path = "C:\\Windows\\System32\\rundll32.exe".to_owned();
    agent.archon_magic = None;

    assert_eq!(classify_agent(&agent, true, false), AgentKind::Demon);
}
