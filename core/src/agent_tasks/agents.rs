//! agent 任务的执行入口：把操作台消息转成 Demon job 序列并入队。
//!
//! 本文件从原 teamserver 的 `websocket/dispatch/agents.rs` 抽出，去掉了
//! WebSocket 会话、操作员上下文与消息清洗层；业务逻辑（job 编码、入队、
//! socket 中继分派）保持原样，仅供 master 单进程直接调用。

use red_cell_common::app_event::{AppEvent, EventPayload};
use red_cell_common::demon::DemonCommand;
use red_cell_common::operator::{AgentTaskInfo, FlatInfo};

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
    mut event: EventPayload<AgentTaskInfo>,
) -> Result<usize, AgentCommandError> {
    event.meta.user = actor.to_owned();
    let agent_id = parse_agent_id(&event.info.demon_id)?;
    let _agent =
        registry.get(agent_id).await.ok_or(crate::TeamserverError::AgentNotFound { agent_id })?;

    let queued_jobs = if let Some(note) = note_from_task(&event.info)? {
        registry.set_note(agent_id, note).await?;
        0
    } else if let Some(result) =
        handle_teamserver_socket_task(sockets, agent_id, &event.info).await?
    {
        // socket 中继（socks add/list/kill/clear）不走 agent job 队列，
        // 结果直接以团队日志形式回显给操作台。
        broadcast_teamserver_line(events, actor, &result);
        0
    } else {
        let jobs = build_jobs(&event.info, actor)?;
        // 2590 的 stop/start 会让 agent 重建推流器、帧序号从 0 重新开始。
        // 在命令入队时复位重组器，保证新流第一帧不会被陈旧序号检查丢掉；
        // 启停都复位是幂等的，也能覆盖 agent 已自行停流后 UI 再点启动的情况。
        if jobs.iter().any(|job| job.command == u32::from(DemonCommand::CommandScreenStream)) {
            crate::frame_sink::FrameSink::global().reset(agent_id);
        }
        // 同一 request_id 的任务被重新下发时（agent 重连后重发、AI 重试），
        // 上一轮没凑齐的分片会和本轮新分片混在同一张表里；入队即按
        // (agent, request) 复位，让每次执行都从空表开始。非分片命令入队时
        // 表里本来就没有条目，这条复位是空操作。
        for job in &jobs {
            let dropped = crate::dispatch::global_bof_chunk_tracker()
                .discard_request(agent_id, job.request_id);
            if dropped > 0 {
                tracing::info!(
                    agent_id,
                    request_id = job.request_id,
                    dropped,
                    "入队前清理上一轮 BOF 残留分片"
                );
            }
        }
        let queued_jobs = jobs.len();
        for job in jobs {
            registry.enqueue_job(agent_id, job).await?;
        }
        queued_jobs
    };

    events.broadcast(AppEvent::AgentTask(event));
    Ok(queued_jobs)
}

/// 处理 agent 下线/移除：清理注册表与 socket 中继，并广播移除事件。
pub async fn handle_agent_remove(
    registry: &AgentRegistry,
    sockets: &SocketRelayManager,
    events: &EventBus,
    event: EventPayload<FlatInfo>,
) -> Result<(), AgentCommandError> {
    let Some(agent_id) = flat_info_string(&event.info, &["AgentID", "DemonID"]) else {
        return Err(AgentCommandError::InvalidRemovePayload);
    };
    let agent_id = parse_agent_id(&agent_id)?;

    match registry.remove(agent_id).await {
        Ok(_) => {
            sockets.remove_agent(agent_id).await;
            events.broadcast(AppEvent::AgentRemove(event));
        }
        Err(error) => {
            return Err(error.into());
        }
    }
    Ok(())
}

/// 解析 `socks add` 的参数：兼容裸端口与 `绑定地址:端口` 两种写法。
///
/// 用最后一个 `:` 切分：前半段为空或全为数字时，整串仍按端口处理（旧用法与
/// 形如 `:1080` 的误写都会落到端口解析错误）；否则前半段作为绑定地址返回。
/// 当前不支持 IPv6 字面量（例如 `[::]:1080`），需要时再扩展。
fn parse_socks_add_params(raw: &str) -> (Option<&str>, &str) {
    let raw = raw.trim();
    match raw.rsplit_once(':') {
        Some((bind, port))
            if !bind.is_empty() && !bind.chars().all(|value| value.is_ascii_digit()) =>
        {
            (Some(bind), port)
        }
        _ => (None, raw),
    }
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
        "socks add" => {
            // 支持两种参数形态：裸端口 `1080`，或 `<绑定地址>:<端口>`（如 `0.0.0.0:1080`）。
            let raw_params = required_string(info, &["Params", "Arguments"], "Params")?;
            let (bind, port) = parse_socks_add_params(&raw_params);
            Some(sockets.add_socks_server_on(agent_id, bind, port).await?)
        }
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
