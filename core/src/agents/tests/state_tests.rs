use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::{AgentRegistry, TRANSFER_LEASE_MAX_AGE};
use super::{sample_agent, test_database};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::database::TeamserverError;

#[tokio::test]
async fn update_agent_replaces_snapshot_and_persists() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let mut agent = sample_agent(0x1000_0005);
    registry.insert_with_listener(agent.clone(), "http-alpha").await?;

    agent.sleep_delay = 60;
    agent.reason = "updated".to_owned();
    agent.last_call_in = "2026-03-09T20:00:00Z".to_owned();
    registry.update_agent_with_listener(agent.clone(), "http-beta").await?;

    assert_eq!(registry.get(agent.agent_id).await, Some(agent.clone()));
    assert_eq!(database.agents().get(agent.agent_id).await?, Some(agent));
    assert_eq!(registry.listener_name(0x1000_0005).await.as_deref(), Some("http-beta"));
    Ok(())
}

#[tokio::test]
async fn mark_dead_updates_memory_and_database() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_0006);
    let cleaned = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cleanup_observer = cleaned.clone();
    registry.register_cleanup_hook(move |agent_id| {
        let cleaned = cleanup_observer.clone();
        async move {
            let mut cleaned = cleaned.lock().expect("cleanup tracker lock should succeed");
            cleaned.push(agent_id);
        }
    });
    registry.insert(agent.clone()).await?;

    registry.mark_dead(agent.agent_id, "lost contact").await?;

    let stored = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!stored.active);
    assert_eq!(stored.reason, "lost contact");

    let persisted = database
        .agents()
        .get(agent.agent_id)
        .await?
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!persisted.active);
    assert_eq!(persisted.reason, "lost contact");
    assert_eq!(
        cleaned.lock().expect("cleanup tracker lock should succeed").as_slice(),
        &[agent.agent_id]
    );

    Ok(())
}

#[tokio::test]
async fn set_note_updates_memory_and_database() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_000C);
    registry.insert(agent.clone()).await?;

    let updated = registry.set_note(agent.agent_id, "tracked through VPN").await?;

    assert_eq!(updated.note, "tracked through VPN");
    assert_eq!(
        registry
            .get(agent.agent_id)
            .await
            .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?
            .note,
        "tracked through VPN"
    );
    assert_eq!(
        database
            .agents()
            .get(agent.agent_id)
            .await?
            .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?
            .note,
        "tracked through VPN"
    );

    Ok(())
}

#[tokio::test]
async fn remove_deletes_agent_from_memory_and_database() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_000D);
    let cleaned = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cleanup_observer = cleaned.clone();
    registry.register_cleanup_hook(move |agent_id| {
        let cleaned = cleanup_observer.clone();
        async move {
            let mut cleaned = cleaned.lock().expect("cleanup tracker lock should succeed");
            cleaned.push(agent_id);
        }
    });
    registry.insert(agent.clone()).await?;

    let removed = registry.remove(agent.agent_id).await?;

    assert_eq!(removed, agent);
    assert!(registry.get(agent.agent_id).await.is_none());
    assert_eq!(database.agents().get(agent.agent_id).await?, None);
    assert_eq!(
        cleaned.lock().expect("cleanup tracker lock should succeed").as_slice(),
        &[agent.agent_id]
    );

    Ok(())
}

#[tokio::test]
async fn set_last_call_in_updates_memory_and_database() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_000B);
    registry.insert(agent.clone()).await?;

    let updated = registry.set_last_call_in(agent.agent_id, "2026-03-09T21:00:00Z").await?;

    assert_eq!(updated.last_call_in, "2026-03-09T21:00:00Z");
    assert_eq!(
        registry
            .get(agent.agent_id)
            .await
            .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?
            .last_call_in,
        "2026-03-09T21:00:00Z"
    );
    assert_eq!(
        database
            .agents()
            .get(agent.agent_id)
            .await?
            .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?
            .last_call_in,
        "2026-03-09T21:00:00Z"
    );

    Ok(())
}

#[tokio::test]
async fn set_last_call_in_revives_inactive_agent_and_clears_reason() -> Result<(), TeamserverError>
{
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_00C0);
    registry.insert(agent.clone()).await?;
    registry.mark_dead(agent.agent_id, "agent timed out").await?;

    let updated = registry.set_last_call_in(agent.agent_id, "2026-03-09T21:05:00Z").await?;

    assert!(updated.active);
    assert!(updated.reason.is_empty());
    assert_eq!(updated.last_call_in, "2026-03-09T21:05:00Z");
    let persisted = database
        .agents()
        .get(agent.agent_id)
        .await?
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(persisted.active);
    assert!(persisted.reason.is_empty());

    Ok(())
}

#[tokio::test]
async fn set_last_call_in_revival_persists_cleared_reason_across_load()
-> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_00C1);
    registry.insert(agent.clone()).await?;
    registry.mark_dead(agent.agent_id, "connection lost").await?;

    registry.set_last_call_in(agent.agent_id, "2026-03-09T22:00:00Z").await?;

    let reloaded = AgentRegistry::load(database).await?;
    let restored = reloaded
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(restored.active);
    assert!(restored.reason.is_empty());
    assert_eq!(restored.last_call_in, "2026-03-09T22:00:00Z");

    Ok(())
}

#[tokio::test]
async fn set_last_call_in_returns_agent_not_found_for_unknown_id() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database);
    let unknown_id = 0x1000_00C2_u32;

    let error = registry
        .set_last_call_in(unknown_id, "2026-03-09T22:00:00Z")
        .await
        .expect_err("set_last_call_in must fail for an unknown agent_id");

    assert!(matches!(error, TeamserverError::AgentNotFound { agent_id } if agent_id == unknown_id));

    Ok(())
}

#[tokio::test]
async fn set_last_call_in_rolls_back_in_memory_state_on_persistence_failure()
-> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let mut agent = sample_agent(0x1000_00C3);
    // Start the agent as inactive with a reason so the revival branch is exercised.
    agent.active = false;
    agent.reason = "connection lost".to_owned();
    agent.last_call_in = "2026-03-09T18:00:00Z".to_owned();
    registry.insert(agent.clone()).await?;
    // Mark dead through the registry so persistence is consistent.
    registry.mark_dead(agent.agent_id, "connection lost").await?;

    let before = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;

    // Close the pool to force any subsequent DB write to fail.
    database.close().await;

    let result = registry.set_last_call_in(agent.agent_id, "2026-03-10T12:00:00Z").await;
    assert!(result.is_err(), "set_last_call_in must fail when the database is closed");

    // The in-memory record must be unchanged — no partial mutation.
    let after = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert_eq!(after.last_call_in, before.last_call_in);
    assert_eq!(after.active, before.active);
    assert_eq!(after.reason, before.reason);

    Ok(())
}

#[tokio::test]
async fn mark_dead_returns_agent_not_found_for_unknown_id() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database);
    let unknown_id = 0xFFFF_FFFF_u32;

    let error = registry
        .mark_dead(unknown_id, "reason")
        .await
        .expect_err("mark_dead must fail for an unknown agent_id");

    assert!(matches!(error, TeamserverError::AgentNotFound { agent_id } if agent_id == unknown_id));

    Ok(())
}

#[tokio::test]
async fn mark_dead_on_already_dead_agent_is_idempotent() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_00DD);
    let cleaned = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cleanup_observer = cleaned.clone();
    registry.register_cleanup_hook(move |agent_id| {
        let cleaned = cleanup_observer.clone();
        async move {
            let mut cleaned = cleaned.lock().expect("cleanup tracker lock should succeed");
            cleaned.push(agent_id);
        }
    });
    registry.insert(agent.clone()).await?;

    // First call: mark the agent dead.
    registry.mark_dead(agent.agent_id, "lost contact").await?;
    let after_first = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!after_first.active);
    assert_eq!(after_first.reason, "lost contact");

    // Second call: mark the already-dead agent dead again with a different reason.
    registry.mark_dead(agent.agent_id, "operator kill").await?;
    let after_second = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!after_second.active);
    assert_eq!(after_second.reason, "operator kill");

    // Verify the database also reflects the updated reason.
    let persisted = database
        .agents()
        .get(agent.agent_id)
        .await?
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!persisted.active);
    assert_eq!(persisted.reason, "operator kill");

    // Cleanup hooks fire on every mark_dead call (current behavior).
    assert_eq!(
        cleaned.lock().expect("cleanup tracker lock should succeed").as_slice(),
        &[agent.agent_id, agent.agent_id]
    );

    Ok(())
}

#[tokio::test]
async fn set_note_returns_agent_not_found_for_unknown_id() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database);
    let unknown_id = 0xFFFF_FFFF_u32;

    let error = registry
        .set_note(unknown_id, "note")
        .await
        .expect_err("set_note must fail for an unknown agent_id");

    assert!(matches!(error, TeamserverError::AgentNotFound { agent_id } if agent_id == unknown_id));

    Ok(())
}

// ── 传输租约最长有效期（mrpyu）────────────────────────────────────

/// 超过最长有效期的租约必须是“不可见”的：活性巡检不能因此跳过该代理。
#[tokio::test]
async fn stale_transfer_lease_stops_suppressing_liveness() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database);
    let agent_id = 0x1000_0011;
    let stale_at = Instant::now() - TRANSFER_LEASE_MAX_AGE - Duration::from_secs(1);

    let stale = registry.begin_transfer_at(agent_id, stale_at);
    assert!(
        !registry.has_active_transfer(agent_id),
        "a lease older than TRANSFER_LEASE_MAX_AGE must not suppress the liveness check"
    );

    // 记录已被剔除，泄漏的租约随后 drop 不能 panic，也不能影响其它租约。
    drop(stale);
    assert!(!registry.has_active_transfer(agent_id));
    Ok(())
}

/// 同一代理上“一个过期 + 一个健康”的并发租约：只剔除过期的，健康的继续生效。
#[tokio::test]
async fn stale_lease_does_not_hide_fresh_concurrent_lease() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database);
    let agent_id = 0x1000_0012;
    let stale_at = Instant::now() - TRANSFER_LEASE_MAX_AGE - Duration::from_secs(1);

    let fresh = registry.begin_transfer(agent_id);
    let stale = registry.begin_transfer_at(agent_id, stale_at);
    assert!(registry.has_active_transfer(agent_id), "fresh lease must survive pruning");

    drop(stale);
    assert!(
        registry.has_active_transfer(agent_id),
        "dropping the pruned stale lease must not release the fresh one"
    );

    drop(fresh);
    assert!(!registry.has_active_transfer(agent_id));
    Ok(())
}

// ── P15 停机回填 last_call_in ──────────────────────────────────

#[tokio::test]
async fn mark_dead_backfills_last_call_in_for_online_agent() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_00D0);
    registry.insert(agent.clone()).await?;

    registry.mark_dead(agent.agent_id, "connection lost").await?;

    let stored = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!stored.active);
    assert_eq!(stored.reason, "connection lost");
    assert!(!stored.last_call_in.is_empty(), "停机时必须回填 last_call_in");
    let stored_at =
        OffsetDateTime::parse(&stored.last_call_in, &Rfc3339).expect("回填时间必须符合 RFC3339");
    let previous_at = OffsetDateTime::parse(&agent.last_call_in, &Rfc3339)
        .expect("样例代理自带的回连时间必须合法");
    assert!(stored_at >= previous_at, "回填时间不能早于原有回连时间");

    // 重启（重新 load）后仍要保留，否则前端时间列又会退回 --:--:--。
    let reloaded = AgentRegistry::load(database).await?;
    let restored = reloaded
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert_eq!(restored.last_call_in, stored.last_call_in);

    Ok(())
}

#[tokio::test]
async fn mark_dead_keeps_last_call_in_for_already_inactive_agent() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let mut agent = sample_agent(0x1000_00D1);
    // 预置为已离线：模拟重复清理或 pivot 父节点连带下线。
    agent.active = false;
    agent.reason = "previous failure".to_owned();
    agent.last_call_in = "2026-03-09T18:46:00Z".to_owned();
    registry.insert(agent.clone()).await?;

    registry.mark_dead(agent.agent_id, "pivot parent disconnected").await?;

    let stored = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(!stored.active);
    assert_eq!(stored.reason, "pivot parent disconnected");
    assert_eq!(
        stored.last_call_in, "2026-03-09T18:46:00Z",
        "已离线代理不能被重复清理刷出新的回连时间"
    );

    let persisted = database
        .agents()
        .get(agent.agent_id)
        .await?
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert_eq!(persisted.last_call_in, "2026-03-09T18:46:00Z");

    Ok(())
}

#[tokio::test]
async fn mark_dead_rolls_back_memory_when_persistence_fails() -> Result<(), TeamserverError> {
    let database = test_database().await?;
    let registry = AgentRegistry::new(database.clone());
    let agent = sample_agent(0x1000_00D2);
    registry.insert(agent.clone()).await?;

    // 关闭连接池，强制后续写库失败。
    database.close().await;

    let result = registry.mark_dead(agent.agent_id, "connection lost").await;
    assert!(result.is_err(), "数据库关闭后 mark_dead 必须失败");

    let stored = registry
        .get(agent.agent_id)
        .await
        .ok_or(TeamserverError::AgentNotFound { agent_id: agent.agent_id })?;
    assert!(stored.active, "持久化失败必须回滚内存中的 active");
    assert!(stored.reason.is_empty(), "持久化失败必须回滚内存中的 reason");
    assert_eq!(stored.last_call_in, agent.last_call_in, "持久化失败必须回滚 last_call_in");

    Ok(())
}
