//! agent 任务的执行入口：把操作台消息转成 Demon job 序列并入队。
//!
//! 本文件从原 teamserver 的 `websocket/dispatch/agents.rs` 抽出，去掉了
//! WebSocket 会话、操作员上下文与消息清洗层；业务逻辑（job 编码、入队、
//! socket 中继分派）保持原样，仅供 master 单进程直接调用。

use red_cell_common::demon::DemonCommand;
use red_cell_common::operator::{AgentTaskInfo, FlatInfo, Message, OperatorMessage};

use crate::agent_tasks::command_enc::{
    build_jobs, flat_info_string, note_from_task, parse_agent_id, required_string, socket_command,
};
use crate::events::broadcast_teamserver_line;
use crate::{AgentRegistry, EventBus, SocketRelayManager};

use super::AgentCommandError;

/// 执行一条操作台 agent 任务：编码成 job、入队，并把任务回显广播给 UI。
///
/// 返回入队的 job 数量（备注类任务与 socket 中继类任务返回 0）。
/// `actor` 是发起人标识，会写进消息头与 job 的 `operator` 字段；
/// 单用户模式下固定为 master 侧传入的用户名。
pub async fn execute_agent_task(
    registry: &AgentRegistry,
    sockets: &SocketRelayManager,
    events: &EventBus,
    actor: &str,
    mut message: Message<AgentTaskInfo>,
) -> Result<usize, AgentCommandError> {
    message.head.user = actor.to_owned();
    let agent_id = parse_agent_id(&message.info.demon_id)?;
    let _agent =
        registry.get(agent_id).await.ok_or(crate::TeamserverError::AgentNotFound { agent_id })?;

    let queued_jobs = if let Some(note) = note_from_task(&message.info)? {
        registry.set_note(agent_id, note).await?;
        0
    } else if let Some(result) =
        handle_teamserver_socket_task(sockets, agent_id, &message.info).await?
    {
        // socket 中继（socks add/list/kill/clear）不走 agent job 队列，
        // 结果直接以团队日志形式回显给操作台。
        broadcast_teamserver_line(events, actor, &result);
        0
    } else {
        let jobs = build_jobs(&message.info, actor)?;
        // 2590 的 stop/start 会让 agent 重建推流器、帧序号从 0 重新开始。
        // 在命令入队时复位重组器，保证新流第一帧不会被陈旧序号检查丢掉；
        // 启停都复位是幂等的，也能覆盖 agent 已自行停流后 UI 再点启动的情况。
        if jobs.iter().any(|job| job.command == u32::from(DemonCommand::CommandScreenStream)) {
            crate::frame_sink::FrameSink::global().reset(agent_id);
        }
        let queued_jobs = jobs.len();
        for job in jobs {
            registry.enqueue_job(agent_id, job).await?;
        }
        queued_jobs
    };

    events.broadcast(OperatorMessage::AgentTask(message));
    Ok(queued_jobs)
}

/// 处理 agent 下线/移除：清理注册表与 socket 中继，并广播移除事件。
pub async fn handle_agent_remove(
    registry: &AgentRegistry,
    sockets: &SocketRelayManager,
    events: &EventBus,
    message: Message<FlatInfo>,
) -> Result<(), AgentCommandError> {
    let Some(agent_id) = flat_info_string(&message.info, &["AgentID", "DemonID"]) else {
        return Err(AgentCommandError::InvalidRemovePayload);
    };
    let agent_id = parse_agent_id(&agent_id)?;

    match registry.remove(agent_id).await {
        Ok(_) => {
            sockets.remove_agent(agent_id).await;
            events.broadcast(OperatorMessage::AgentRemove(message));
        }
        Err(error) => {
            return Err(error.into());
        }
    }
    Ok(())
}

/// 分派 teamserver 侧（不需要 agent 参与）的 socket 中继子命令。
///
/// 仅当命令号是 `CommandSocket` 且子命令命中 socks 四类操作时返回 `Some(回显文本)`；
/// 其余情况返回 `None`，交回普通 job 编码路径。
async fn handle_teamserver_socket_task(
    sockets: &SocketRelayManager,
    agent_id: u32,
    info: &AgentTaskInfo,
) -> Result<Option<String>, AgentCommandError> {
    if info.command_id.trim() != u32::from(DemonCommand::CommandSocket).to_string() {
        return Ok(None);
    }

    let (_, command) = socket_command(info)?;
    let result = match command.as_str() {
        "socks add" => Some(
            sockets
                .add_socks_server(
                    agent_id,
                    &required_string(info, &["Params", "Arguments"], "Params")?,
                )
                .await?,
        ),
        "socks list" => Some(sockets.list_socks_servers(agent_id).await),
        "socks kill" => Some(
            sockets
                .remove_socks_server(
                    agent_id,
                    &required_string(info, &["Params", "Arguments"], "Params")?,
                )
                .await?,
        ),
        "socks clear" => Some(sockets.clear_socks_servers(agent_id).await?),
        _ => None,
    };

    Ok(result)
}
