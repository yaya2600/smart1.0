//! Session command allowlist and default-agent injection for NDJSON lines.

use std::collections::HashSet;
use std::sync::LazyLock;

use crate::AgentId;
use crate::error::CliError;

/// 会话 NDJSON 允许的 `cmd` 白名单。
///
/// 必须与 teamserver 的 `build_session_rest_request` 分支保持一致；
/// teamserver 的单元测试会直接读取本文件做一致性校验。
static SESSION_KNOWN_COMMANDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "status",
        "agent.list",
        "agent.show",
        "agent.exec",
        "agent.output",
        "agent.task_status",
        "agent.kill",
        "agent.upload",
        "agent.download",
        "agent.groups",
        "agent.set_groups",
        "agent.packet_ring",
        "agent.upload_init",
        "agent.upload_chunk",
        "agent.upload_commit",
        "agent.upload_status",
        "agent.upload_cancel",
        "listener.list",
        "listener.show",
        "listener.create",
        "listener.update",
        "listener.start",
        "listener.stop",
        "listener.delete",
        "listener.mark",
        "listener.access",
        "listener.set_access",
        "listener.reload_tls",
        "operator.list",
        "operator.create",
        "operator.delete",
        "operator.set_role",
        "operator.show_agent_groups",
        "operator.set_agent_groups",
        "operator.whoami",
        "operator.active",
        "operator.logout",
        "audit.list",
        "audit.create",
        "audit.purge",
        "log.list",
        "log.tail",
        "session_activity.list",
        "credential.list",
        "credential.create",
        "credential.show",
        "job.list",
        "job.show",
        "loot.list",
        "loot.download",
        "loot.show",
        "payload.list",
        "payload.build",
        "payload.job",
        "payload.download",
        "payload.capabilities",
        "payload.import",
        "payload.build_script",
        "payload.delete",
        "payload_cache.flush",
        "payload-cache.flush",
        "transfer.list",
        "transfer.clear",
        "transfer.delete",
        "webhooks.stats",
        "debug.server_logs",
        "debug.corpus_keys",
        "profile",
        "metrics",
        "ai.status",
        "ai.run",
        "ai.knowledge_list",
        "ai.knowledge_insert",
        "ai.knowledge_delete",
        "ai.distill",
    ])
});

#[inline]
pub(crate) fn is_known_session_command(cmd: &str) -> bool {
    SESSION_KNOWN_COMMANDS.contains(cmd)
}

pub(crate) fn normalize_agent_id_field(
    cmd: &str,
    value: &mut serde_json::Value,
    default_agent: Option<AgentId>,
) -> Result<(), CliError> {
    if !command_accepts_agent_id(cmd) {
        return Ok(());
    }

    let Some(object) = value.as_object_mut() else {
        return Ok(());
    };

    let normalized = match object.get("id") {
        Some(raw) if !raw.is_null() => Some(parse_agent_id_value(raw)?),
        _ => default_agent,
    };

    if let Some(id) = normalized {
        object.insert("id".to_owned(), serde_json::json!(id));
    }

    Ok(())
}

fn command_accepts_agent_id(cmd: &str) -> bool {
    matches!(
        cmd,
        "agent.show"
            | "agent.exec"
            | "agent.output"
            | "agent.task_status"
            | "agent.kill"
            | "agent.upload"
            | "agent.download"
            | "agent.groups"
            | "agent.set_groups"
            | "agent.packet_ring"
            | "agent.upload_init"
            | "agent.upload_chunk"
            | "agent.upload_commit"
            | "agent.upload_status"
            | "agent.upload_cancel"
    )
}

fn parse_agent_id_value(value: &serde_json::Value) -> Result<AgentId, CliError> {
    serde_json::from_value::<AgentId>(value.clone())
        .map_err(|err| CliError::InvalidArgs(format!("invalid agent id: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_session_commands_match_teamserver_router() {
        assert!(is_known_session_command("agent.list"));
        assert!(is_known_session_command("credential.list"));
        assert!(is_known_session_command("operator.set_role"));
    }

    #[test]
    fn unknown_session_commands_rejected_before_forward() {
        assert!(!is_known_session_command("agent.lst"));
        assert!(!is_known_session_command("nosuch"));
        assert!(!is_known_session_command(""));
    }
}
