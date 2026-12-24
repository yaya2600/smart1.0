//! agent 业务命令：执行、详情、任务状态、列表、注销。
//!
//! 这一层是旧 REST 会话端点的单进程替身：`dispatch/mod.rs` 已经把
//! `CoreCommand` 拆成具体参数，本文件只做四件事 —— 查注册表、拼
//! `AgentTaskInfo`、交给 `execute_agent_task` 入队、读应答并整理成旧前端
//! 认识的 JSON 形状。Demon 的线格式（字段顺序、base64、大小端）全部由
//! `smartlink_core::agent_tasks` 负责，这里不碰任何一个协议字节。

use std::time::Duration;

use red_cell_common::demon::{COMMAND_PROC_CREATE_ID, DemonCommand};
use red_cell_common::operator::{AgentTaskInfo, EventCode, FlatInfo, Message, MessageHead};
use serde_json::{Map, Value, json};
use smartlink_core::ai::tools::runtime::AgentKillMode;
use smartlink_core::ai::types::ToolError;
use smartlink_core::{
    AgentResponseRecord, execute_agent_task, handle_agent_remove, next_task_id, now_rfc3339,
    parse_agent_id,
};
use tokio::time::{Instant, sleep};
use tracing::{info, warn};

use super::{
    Core, DEFAULT_RING_FRAMES, EXEC_POLL_INTERVAL, LOCAL_ACTOR, MAX_RING_FRAMES,
    normalize_exec_timeout,
};

/// 写进 `demon_id` 的十六进制宽度。
///
/// 注册表键、应答消息里的 `DemonID`、`parse_agent_id` 都按 8 位十六进制
/// 解析，这里保持同一形状，避免同一条任务在日志与 UI 里出现两种写法。
const DEMON_ID_HEX_WIDTH: usize = 8;

/// `command_line` 的回显前缀，与旧会话命令的展示口径一致。
const EXEC_COMMAND_LINE_PREFIX: &str = "agent exec ";

/// `CommandProc` 的 create 子命令名。
///
/// `proc_subcommand` 同时接受数字 `"4"` 与字符串 `"create"`，这里用可读的
/// 名字，便于日志和 UI 回显辨认。
const PROC_CREATE_SUB_COMMAND: &str = "create";

/// `CommandProc` create 的参数键名。
///
/// 必须塞进 `extra`：`string_field` 只对 `Arguments` / `SubCommand` 做特判，
/// 其余键一律从 `info.extra` 里取。
/// 进程创建子命令的明文命令行字段名（零 Base64）。
const PROC_COMMAND_FIELD: &str = "Command";

/// 终止命令的 `command` 字段取值；`is_exit_command` 认这个别名。
const KILL_COMMAND_NAME: &str = "kill";

/// 终止命令的 `command_line` 回显。
const KILL_COMMAND_LINE: &str = "kill";

/// 注销消息里的 agent 标识字段名；`handle_agent_remove` 接受两选一。
const AGENT_ID_FIELD: &str = "AgentID";

/// 注销消息里的 Demon 标识字段名。
const DEMON_ID_FIELD: &str = "DemonID";

/// 多条应答拼接成一段文本时的分隔符。
const OUTPUT_LINE_SEPARATOR: &str = "\n";

/// 应答类型里代表失败的那个值。
///
/// core 侧写入的是 `"Error"`（见 `core/src/dispatch/output.rs`），比较时
/// 忽略大小写，避免上游改大小写就漏判。
const ERROR_RESPONSE_TYPE: &str = "error";

/// 任务入队失败时返回给 AI 工具的错误码。
const AGENT_TASK_FAILED: &str = "AGENT_TASK_FAILED";

/// 移除 agent 记录失败时返回给 AI 工具的错误码。
const AGENT_REMOVE_FAILED: &str = "AGENT_REMOVE_FAILED";

/// 读取已落库应答失败时返回给 AI 工具的错误码。
const RESPONSES_READ_FAILED: &str = "AGENT_RESPONSES_READ_FAILED";

/// 序列化注册表快照失败时返回给 AI 工具的错误码。
const SERIALIZE_FAILED: &str = "SERIALIZE_FAILED";
/// 命令参数里的 agent 标识键名。
///
/// `agent.output` / `agent.packet_ring` 等读命令沿用旧 REST 的 `id` 查询
/// 参数名，前端与工具调用方不用改字段。
const AGENT_ID_PARAM: &str = "id";

/// `agent.output` 的增量游标参数名。
///
/// 语义是「只取 id 大于该值的应答」，缺省 0 表示从最早一条开始。
const OUTPUT_SINCE_FIELD: &str = "since";

/// `agent.packet_ring` 的帧数参数名。
const PACKET_RING_N_FIELD: &str = "n";

/// 应答 `extra` 里记录进程退出码的键名。
///
/// Demon 侧原样大写写入，读取时不做大小写归一，避免掩盖协议偏差。
const EXIT_CODE_FIELD: &str = "ExitCode";

/// 命令在当前形态下没有后端实现时使用的错误码。
///
/// 与 `listeners` 已废除命令保持同一个码值，前端只需判一次。
const NOT_SUPPORTED_CODE: &str = "NOT_SUPPORTED";

/// 十六进制查表字符集（小写）。
///
/// 手写查表而不是 `format!("{byte:02x}")`：帧内容可能到几十 KB，
/// 逐字节格式化会反复分配，查表只做两次索引和一次 push。
const HEX_DIGITS: [char; 16] =
    ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f'];

/// 每个字节渲染成两个十六进制字符。
const HEX_CHARS_PER_BYTE: usize = 2;

/// 取高半字节需要右移的位数。
const HEX_NIBBLE_SHIFT: u32 = 4;

/// 取低半字节的掩码。
const HEX_LOW_NIBBLE_MASK: u8 = 0x0F;

/// 把 agent id 渲染成注册表 / 线上消息统一的 8 位大写十六进制。
fn demon_id_hex(agent_id: u32) -> String {
    format!("{:0width$X}", agent_id, width = DEMON_ID_HEX_WIDTH)
}

/// 构造操作台 agent 任务消息头。
///
/// 事件族固定为 `Session`（操作台会话事件），子事件由广播时的
/// `OperatorMessage::AgentTask` 决定；时间戳走进程内统一时钟；单用户模式
/// 没有一次性消息，`OneTime` 留空。`User` 会被 `execute_agent_task` 用
/// 调用方传入的 actor 覆盖，这里先写入同一个值保持自洽。
fn task_head() -> MessageHead {
    MessageHead {
        event: EventCode::Session,
        user: LOCAL_ACTOR.to_owned(),
        timestamp: now_rfc3339(),
        one_time: String::new(),
    }
}

/// 解析外部传入的 agent 标识；失败统一映射成参数错误。
///
/// `parse_agent_id` 只认十六进制（可带 `0x` 前缀），所以内部传出去的
/// `demon_id` 必须是 [`demon_id_hex`] 的形状，不能是十进制字符串。
fn parse_agent_or_invalid(agent_id: &str) -> Result<u32, ToolError> {
    parse_agent_id(agent_id)
        .map_err(|error| ToolError::invalid(format!("agent_id 不合法：{error}")))
}

/// 把一条 agent 任务交给 core 编码并入队，返回实际入队的 job 数量。
async fn enqueue_task(core: &Core, info: AgentTaskInfo) -> Result<usize, ToolError> {
    execute_agent_task(
        &core.agents,
        &core.sockets,
        &core.bus,
        LOCAL_ACTOR,
        Message { head: task_head(), info },
    )
    .await
    .map_err(|error| ToolError::api(AGENT_TASK_FAILED, error.to_string()))
}

/// 读取某条任务已经落库的应答行。
///
/// `task_id` 精确匹配；`request_id` 只用来兜住「应答行没有 `task_id`」的
/// 历史数据，因此调用方拿得到数值时才传 `Some`。
async fn fetch_responses(
    core: &Core,
    agent_id: u32,
    task_id: &str,
    request_id: Option<u32>,
) -> Result<Vec<AgentResponseRecord>, ToolError> {
    core.db
        .agent_responses()
        .list_correlated_for_task(agent_id, task_id, request_id)
        .await
        .map_err(|error| ToolError::api(RESPONSES_READ_FAILED, error.to_string()))
}

/// 把应答行压成 `(标准输出, 错误文本)`。
///
/// 成功行优先取 `output`，为空时退回 `message`（部分回调只带状态文本）；
/// 失败行反向处理，优先取 `output` 再退回 `message`。空行直接丢弃，避免
/// 返回一串无意义的换行。
fn summarize_responses(responses: &[AgentResponseRecord]) -> (String, Option<String>) {
    let mut lines: Vec<&str> = Vec::new();
    let mut errors: Vec<&str> = Vec::new();

    for record in responses {
        let output = record.output.trim();
        let message = record.message.trim();
        if record.response_type.eq_ignore_ascii_case(ERROR_RESPONSE_TYPE) {
            let text = if output.is_empty() { message } else { output };
            if !text.is_empty() {
                errors.push(text);
            }
            continue;
        }
        let text = if output.is_empty() { message } else { output };
        if !text.is_empty() {
            lines.push(text);
        }
    }

    let output = lines.join(OUTPUT_LINE_SEPARATOR);
    let error = if errors.is_empty() { None } else { Some(errors.join(OUTPUT_LINE_SEPARATOR)) };
    (output, error)
}

/// 组装 `agent exec` 的任务消息（明文 UTF-8 直传，零 Base64）。
///
/// `CommandID` 缺省时为 `4112`（`CommandProc`），补 `SubCommand=create` 与
/// `extra["Command"]` 明文命令行；其它命令号把原始命令行放进 `Arguments`。
fn build_exec_task(agent_id: u32, command: &str, command_id: &str, task_id: &str) -> AgentTaskInfo {
    let mut info = AgentTaskInfo {
        task_id: task_id.to_owned(),
        command_line: format!("{EXEC_COMMAND_LINE_PREFIX}{command}"),
        demon_id: demon_id_hex(agent_id),
        command_id: command_id.to_owned(),
        ..AgentTaskInfo::default()
    };

    if info.command_id == COMMAND_PROC_CREATE_ID {
        info.sub_command = Some(PROC_CREATE_SUB_COMMAND.to_owned());
        // 传给内核的是明文原始命令行（不经过 Base64 编解码往返）。
        info.extra.insert(PROC_COMMAND_FIELD.to_owned(), Value::String(command.to_owned()));
    } else {
        info.arguments = Some(command.to_owned());
    }

    info
}

/// 直接按原始二进制载荷把一条 agent 任务入队（零 Base64，供 Tauri 2 二进制 IPC 调用）。
///
/// 2600（输入批次）与 2610（剪贴板）在入队前用 `red_cell_common` 原生编解码器校验；
/// 2590（屏幕流启停）在入队前复位 `FrameSink` 重组器，语义与 `execute_agent_task` 一致。
pub(crate) async fn enqueue_raw_command(
    core: &Core,
    agent_id: &str,
    command_id: u32,
    command_line: &str,
    payload: Vec<u8>,
) -> Result<Value, ToolError> {
    let parsed_agent_id = parse_agent_id(agent_id)
        .map_err(|error| ToolError::invalid(format!("agent_id 不合法：{error}")))?;
    let _agent = core
        .agents
        .get(parsed_agent_id)
        .await
        .ok_or_else(|| ToolError::not_found(format!("agent `{agent_id}` 不存在")))?;

    if command_id == u32::from(DemonCommand::CommandInput) {
        red_cell_common::input::decode(&payload)
            .map_err(|error| ToolError::invalid(format!("2600 输入批次二进制载荷无效：{error}")))?;
        // 优先走实时 UDP/KCP 通道直传 Specter（延迟从 ~300 ms 降至 ~10 ms），
        // UDP 未建链或满载时无缝回落下面的 HTTP 任务队列。
        match core.screen.try_enqueue_kcp_downlink(
            parsed_agent_id,
            smartlink_core::screen_udp_kcp_dispatch::KCP_CHAN_SCREEN_INPUT,
            0,
            payload,
        ) {
            Ok(()) => {
                return Ok(json!({
                    "task_id": "udp-kcp",
                    "queued_jobs": 1,
                    "transport": "udp-kcp"
                }));
            }
            Err(returned_payload) => {
                return enqueue_raw_command_via_http(
                    core,
                    parsed_agent_id,
                    command_id,
                    command_line,
                    returned_payload,
                )
                .await;
            }
        }
    } else if command_id == u32::from(DemonCommand::CommandClipboard) {
        red_cell_common::clipboard::decode_request(&payload)
            .map_err(|error| ToolError::invalid(format!("2610 剪贴板二进制载荷无效：{error}")))?;
        // 屏幕 UDP/KCP 已建链时优先直传 2610 剪贴板，消除 HTTP 轮询往返延迟；失败自动回落 HTTP。
        match core.screen.try_enqueue_kcp_downlink(
            parsed_agent_id,
            smartlink_core::screen_udp_kcp_dispatch::KCP_CHAN_CLIPBOARD,
            0,
            payload,
        ) {
            Ok(()) => {
                return Ok(json!({
                    "task_id": "udp-kcp-clipboard",
                    "queued_jobs": 1,
                    "transport": "udp-kcp"
                }));
            }
            Err(returned_payload) => {
                return enqueue_raw_command_via_http(
                    core,
                    parsed_agent_id,
                    command_id,
                    command_line,
                    returned_payload,
                )
                .await;
            }
        }
    }

    enqueue_raw_command_via_http(core, parsed_agent_id, command_id, command_line, payload).await
}

/// 经 HTTP 任务队列下发原始二进制命令（非 2600 或 UDP 未就绪时的回落路径）。
async fn enqueue_raw_command_via_http(
    core: &Core,
    parsed_agent_id: u32,
    command_id: u32,
    command_line: &str,
    payload: Vec<u8>,
) -> Result<Value, ToolError> {
    if command_id == u32::from(DemonCommand::CommandScreenStream) {
        smartlink_core::FrameSink::global().reset(parsed_agent_id);
    }

    let task_id = next_task_id();
    let created_at = now_rfc3339();
    let request_id = smartlink_core::agent_tasks::command_enc::random_u32();
    let display_line = if command_line.trim().is_empty() {
        format!("command {command_id}")
    } else {
        command_line.to_owned()
    };

    let job = smartlink_core::Job {
        command: command_id,
        request_id,
        payload,
        command_line: display_line.clone(),
        task_id: task_id.clone(),
        created_at,
        operator: LOCAL_ACTOR.to_owned(),
    };

    core.agents
        .enqueue_job(parsed_agent_id, job)
        .await
        .map_err(|error| ToolError::api(AGENT_TASK_FAILED, error.to_string()))?;

    let info = AgentTaskInfo {
        task_id: task_id.clone(),
        command_line: display_line,
        demon_id: demon_id_hex(parsed_agent_id),
        command_id: command_id.to_string(),
        ..AgentTaskInfo::default()
    };
    core.bus.broadcast(red_cell_common::operator::OperatorMessage::AgentTask(Message {
        head: task_head(),
        info,
    }));

    info!(
        agent_id = %demon_id_hex(parsed_agent_id),
        command_id,
        task_id = %task_id,
        "agent 原始二进制命令已入队"
    );

    Ok(json!({ "task_id": task_id, "queued_jobs": 1 }))
}

/// 组装终止任务并入队，返回 `(task_id, queued_jobs)`。
///
/// 终止走 `CommandExit`（92）：`is_exit_command` 也认 `command="kill"` 这个
/// 别名，`exit_method` 在 `arguments` 不是 `"process"` 时取 1（常规退出）。
async fn enqueue_kill(core: &Core, agent_id: u32) -> Result<(String, usize), ToolError> {
    let task_id = next_task_id();
    let info = AgentTaskInfo {
        task_id: task_id.clone(),
        command_line: KILL_COMMAND_LINE.to_owned(),
        demon_id: demon_id_hex(agent_id),
        command_id: u32::from(DemonCommand::CommandExit).to_string(),
        command: Some(KILL_COMMAND_NAME.to_owned()),
        ..AgentTaskInfo::default()
    };
    let queued_jobs = enqueue_task(core, info).await?;
    Ok((task_id, queued_jobs))
}

/// 删除 agent 的服务端记录并广播移除事件。
///
/// 复用 `handle_agent_remove`：它内部会走 `AgentRegistry::remove`（清链路、
/// 清请求上下文、删内存项与数据库行、跑清理钩子），再清 socket 中继并广播
/// `OperatorMessage::AgentRemove`，不重复实现一遍生命周期。
async fn remove_agent(core: &Core, hex_id: &str) -> Result<(), ToolError> {
    let mut info = FlatInfo::default();
    info.fields.insert(AGENT_ID_FIELD.to_owned(), Value::String(hex_id.to_owned()));
    info.fields.insert(DEMON_ID_FIELD.to_owned(), Value::String(hex_id.to_owned()));

    handle_agent_remove(&core.agents, &core.sockets, &core.bus, Message { head: task_head(), info })
        .await
        .map_err(|error| ToolError::api(AGENT_REMOVE_FAILED, error.to_string()))
}

/// 向 agent 下发命令；`wait=true` 时轮询到输出或超时。
///
/// 返回形状：`{task_id, queued_jobs}`；`wait=true` 时追加
/// `{output, error, completed}`。超时不算失败，用 `completed=false` 表达，
/// 调用方可以拿 `task_id` 继续查 `task_status`。
pub(super) async fn exec(
    core: &Core,
    agent_id: &str,
    command: &str,
    command_id: Option<&str>,
    wait: bool,
    timeout_secs: u64,
) -> Result<Value, ToolError> {
    let agent_id = parse_agent_or_invalid(agent_id)?;
    if command.trim().is_empty() {
        return Err(ToolError::invalid("command 不能为空"));
    }

    let command_id = command_id.unwrap_or(COMMAND_PROC_CREATE_ID).trim().to_owned();
    if command_id.is_empty() {
        return Err(ToolError::invalid("command_id 不能为空"));
    }

    let task_id = next_task_id();
    let info = build_exec_task(agent_id, command, &command_id, &task_id);
    let queued_jobs = enqueue_task(core, info).await?;
    let agent_hex = demon_id_hex(agent_id);
    info!(
        agent_id = %agent_hex,
        task_id = %task_id,
        command_id = %command_id,
        queued_jobs,
        wait,
        "agent exec 已入队"
    );

    if !wait {
        return Ok(json!({ "task_id": task_id, "queued_jobs": queued_jobs }));
    }

    // 0 表示调用方没给超时，回落到默认 30 秒；显式值按 [1, 300] 秒夹紧，
    // 既保证短命令不会被抬到 30 秒，也避免一次工具调用拖成十分钟。
    let timeout_secs = normalize_exec_timeout(timeout_secs);
    // 应答行可能只带 request_id；`next_task_id` 恰好是 8 位十六进制，
    // 能无损还原成数值，解析不了就只按 task_id 匹配。
    let request_id = u32::from_str_radix(&task_id, 16).ok();
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);

    loop {
        if Instant::now() >= deadline {
            warn!(
                agent_id = %agent_hex,
                task_id = %task_id,
                timeout_secs,
                "agent exec 等待输出超时"
            );
            return Ok(json!({
                "task_id": task_id,
                "queued_jobs": queued_jobs,
                "output": "",
                "error": Value::Null,
                "completed": false
            }));
        }

        sleep(EXEC_POLL_INTERVAL).await;

        let responses = fetch_responses(core, agent_id, &task_id, request_id).await?;
        if responses.is_empty() {
            continue;
        }

        let (output, error) = summarize_responses(&responses);
        info!(
            agent_id = %agent_hex,
            task_id = %task_id,
            response_count = responses.len(),
            "agent exec 收到应答"
        );
        return Ok(json!({
            "task_id": task_id,
            "queued_jobs": queued_jobs,
            "output": output,
            "error": error,
            "completed": true
        }));
    }
}

/// 返回单个 agent 的详情。
pub(super) async fn show(core: &Core, agent_id: &str) -> Result<Value, ToolError> {
    let agent_id = parse_agent_or_invalid(agent_id)?;
    let record =
        core.agents.get(agent_id).await.ok_or_else(|| {
            ToolError::not_found(format!("agent {} 不存在", demon_id_hex(agent_id)))
        })?;

    serde_json::to_value(&record)
        .map_err(|error| ToolError::api(SERIALIZE_FAILED, error.to_string()))
}

/// 返回任务派发上下文。
///
/// `JobContext` 没有 `Serialize`，这里按字段逐个拼 JSON：`request_id` 来自
/// 查询结果的元组首位，其余字段原样取自上下文。没有上下文说明任务从未
/// 派发（或已被清理），按 not_found 返回，方便调用方区分「还没轮到」。
pub(super) async fn task_status(
    core: &Core,
    agent_id: &str,
    task_id: &str,
) -> Result<Value, ToolError> {
    let agent_id = parse_agent_or_invalid(agent_id)?;
    let task_id = task_id.trim();
    if task_id.is_empty() {
        return Err(ToolError::invalid("task_id 不能为空"));
    }

    let (request_id, context) = core
        .agents
        .request_context_lookup_by_task_id(agent_id, task_id)
        .await
        .ok_or_else(|| ToolError::not_found(format!("task `{task_id}` 的派发上下文不存在")))?;

    Ok(json!({
        "request_id": request_id,
        "task_id": context.task_id,
        "command_line": context.command_line,
        "created_at": context.created_at,
        "operator": context.operator
    }))
}

/// 返回全部 agent 记录的数组。
///
/// 元素是 `[AgentRecord, listener_name, AgentKind]` 三元组；第三位是
/// `AgentKind::as_str()` 的字符串（该枚举没有 `Serialize`，且 `query`
/// 模块对外不可见），取值 `"Demon"` / `"Archon"` / `"Phantom"` /
/// `"Specter"`。外层不加 `{items,total}`，与旧 REST 的裸数组保持一致。
pub(super) async fn list(core: &Core) -> Result<Value, ToolError> {
    let agents = core.agents.list_with_listeners_and_kind().await;
    let mut items = Vec::with_capacity(agents.len());

    for (record, listener, kind) in agents {
        items.push(
            serde_json::to_value((record, listener, kind.as_str()))
                .map_err(|error| ToolError::api(SERIALIZE_FAILED, error.to_string()))?,
        );
    }

    Ok(Value::Array(items))
}

/// 按模式注销 agent。
///
/// 三种语义以 `AgentKillMode` 的注释为准：
/// - `graceful` 只下发终止命令，记录等 agent 下次回连时移除；
/// - `force` 下发后立刻删服务端记录；
/// - `deregister` 不下发命令，只删服务端记录（离线收尸）。
pub(super) async fn kill(
    core: &Core,
    agent_id: &str,
    mode: AgentKillMode,
) -> Result<Value, ToolError> {
    let agent_id = parse_agent_or_invalid(agent_id)?;
    let agent_hex = demon_id_hex(agent_id);

    // 先确认存在：否则 graceful 会报入队失败、deregister 会报注册表移除
    // 失败，两条路径的错误码不一致。统一成 not_found 更好排查。
    if core.agents.get(agent_id).await.is_none() {
        return Err(ToolError::not_found(format!("agent {agent_hex} 不存在")));
    }

    match mode {
        AgentKillMode::Graceful => {
            let (task_id, queued_jobs) = enqueue_kill(core, agent_id).await?;
            info!(
                agent_id = %agent_hex,
                mode = mode.as_str(),
                task_id = %task_id,
                queued_jobs,
                "已下发 agent 终止命令"
            );
            Ok(json!({
                "agent_id": agent_hex,
                "mode": mode.as_str(),
                "task_id": task_id,
                "queued_jobs": queued_jobs
            }))
        }
        AgentKillMode::Force => {
            let (task_id, queued_jobs) = enqueue_kill(core, agent_id).await?;
            remove_agent(core, &agent_hex).await?;
            info!(
                agent_id = %agent_hex,
                mode = mode.as_str(),
                task_id = %task_id,
                queued_jobs,
                "已下发终止命令并删除 agent 记录"
            );
            Ok(json!({
                "agent_id": agent_hex,
                "mode": mode.as_str(),
                "task_id": task_id,
                "queued_jobs": queued_jobs,
                "removed": true
            }))
        }
        AgentKillMode::Deregister => {
            remove_agent(core, &agent_hex).await?;
            info!(agent_id = %agent_hex, mode = mode.as_str(), "已注销 agent 记录");
            Ok(json!({
                "agent_id": agent_hex,
                "mode": mode.as_str(),
                "removed": true
            }))
        }
    }
}

/// `agent.exec` 的命令行参数名。
const EXEC_COMMAND_PARAM: &str = "command";

/// `agent.exec` 的命令 ID 参数名；缺省时由 [`exec`] 回落到 `CommandProc/create`。
const EXEC_COMMAND_ID_PARAM: &str = "command_id";

/// `agent.exec` 的同步等待开关参数名；缺省 false，只入队不等待。
const EXEC_WAIT_PARAM: &str = "wait";

/// `agent.exec` 的等待超时参数名，单位秒；缺省 0 由 [`exec`] 回落默认值。
const EXEC_TIMEOUT_PARAM: &str = "timeout_secs";

/// `agent.task_status` 的任务号参数名。
const TASK_ID_PARAM: &str = "task_id";

/// `agent.kill` 的终止模式参数名。
const KILL_MODE_PARAM: &str = "mode";

/// `agent.kill` 的布尔快捷参数名；仅在 `mode` 缺省或空串时生效。
const KILL_FORCE_PARAM: &str = "force";

/// 终止模式字符串：只下发终止命令，等 agent 自己退出。
const KILL_MODE_GRACEFUL: &str = "graceful";

/// 终止模式字符串：下发终止命令后立即删除服务端记录。
const KILL_MODE_FORCE: &str = "force";

/// 终止模式字符串：不下发命令，只删服务端记录。
const KILL_MODE_DEREGISTER: &str = "deregister";

/// 会话命令入口：agent 执行、详情、任务状态、列表、注销、输出、封包环，
/// 以及已废除的分组命令。
///
/// `dispatch/mod.rs` 的 `session()` 按业务域串行调用各模块的 `handle()`；
/// 返回 `None` 表示命令不属于本域，交回上一层继续匹配。
/// 这里的命令名与 `core/src/ai/tools/api.rs` 的 `ALLOWED_COMMANDS` 一一对应：
/// 白名单承诺可调的命令必须在分发层有实现，否则模型会反复重试到预算耗尽。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "agent.list" => list(core).await,
        "agent.show" => show_by_param(core, params).await,
        "agent.exec" => exec_by_param(core, params).await,
        "agent.task_status" => task_status_by_param(core, params).await,
        "agent.kill" => kill_by_param(core, params).await,
        "agent.task" => task(core, params).await,
        "agent.output" => output(core, params).await,
        "agent.packet_ring" => packet_ring(core, params).await,
        // 分组 / 访问控制在 v2 已整体废除；旧调用仍可能带这两个命令名，
        // 这里显式报错，避免落到 `NOT_IMPLEMENTED` 让人以为只是没搬完。
        "agent.groups" | "agent.set_groups" => removed_groups(command, params),
        _ => return None,
    };
    Some(out)
}

/// `agent.show` 的参数包装：把 `id` 归一成 8 位十六进制后交给 [`show`]。
async fn show_by_param(core: &Core, params: &Value) -> Result<Value, ToolError> {
    show(core, &demon_id_hex(param_agent_id(params)?)).await
}

/// `agent.exec` 的参数包装。
///
/// 参数形状：`{id, command, command_id?, wait?, timeout_secs?}`。
/// `wait` 缺省 false（只入队）；`timeout_secs` 缺省 0，由 [`exec`] 回落
/// 到默认 30 秒并按 [1, 300] 秒夹紧。
async fn exec_by_param(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_hex = demon_id_hex(param_agent_id(params)?);
    let command = param_required_str(params, EXEC_COMMAND_PARAM)?;
    let command_id = param_opt_str(params, EXEC_COMMAND_ID_PARAM);
    let wait = param_opt_bool(params, EXEC_WAIT_PARAM).unwrap_or(false);
    let timeout_secs = param_opt_u64(params, EXEC_TIMEOUT_PARAM).unwrap_or(0);
    exec(core, &agent_hex, command, command_id, wait, timeout_secs).await
}

/// `agent.task_status` 的参数包装：`{id, task_id}`。
async fn task_status_by_param(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_hex = demon_id_hex(param_agent_id(params)?);
    let task_id = param_required_str(params, TASK_ID_PARAM)?;
    task_status(core, &agent_hex, task_id).await
}

/// `agent.kill` 的参数包装：`{id, mode?, force?}`。
async fn kill_by_param(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_hex = demon_id_hex(param_agent_id(params)?);
    let mode = parse_kill_mode(
        param_opt_str(params, KILL_MODE_PARAM),
        param_opt_bool(params, KILL_FORCE_PARAM),
    )?;
    kill(core, &agent_hex, mode).await
}

/// 解析终止模式，语义与 Tauri 薄壳 `parse_kill_mode` 保持一致。
///
/// 显式 `mode` 优先且大小写不敏感；空串 / 缺省时看 `force`；两者都没有
/// 按 graceful 处理。未知取值直接报参数错误，避免静默降级成更危险的动作。
fn parse_kill_mode(mode: Option<&str>, force: Option<bool>) -> Result<AgentKillMode, ToolError> {
    let Some(mode) = mode.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(if force.unwrap_or(false) {
            AgentKillMode::Force
        } else {
            AgentKillMode::Graceful
        });
    };
    match mode.to_ascii_lowercase().as_str() {
        KILL_MODE_GRACEFUL => Ok(AgentKillMode::Graceful),
        KILL_MODE_FORCE => Ok(AgentKillMode::Force),
        KILL_MODE_DEREGISTER => Ok(AgentKillMode::Deregister),
        _ => Err(ToolError::invalid(format!(
            "agent.kill 不认识的 mode：{mode}（可用 graceful / force / deregister）"
        ))),
    }
}

/// 读取必填字符串参数；缺省或类型不符时给出带参数名的错误。
fn param_required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 读取可选字符串参数；缺省或类型不符时视为未提供。
fn param_opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// 读取可选布尔参数（JSON 布尔与 `"true"` / `"false"` 字符串都接受）。
fn param_opt_bool(params: &Value, key: &str) -> Option<bool> {
    let value = params.get(key)?;
    if let Some(flag) = value.as_bool() {
        return Some(flag);
    }
    value.as_str().and_then(|text| match text.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

/// `agent.task` 的参数包装键。
///
/// 推荐直接传任务体；历史上也有调用方多包一层 `{"task": {...}}`，
/// 解析时两种形态都接受，避免同一语义出现两套命令名。
const TASK_INFO_FIELD: &str = "task";

/// 任务体里参与归一化的四个标量字段名。
///
/// 与 `AgentTaskInfo` 的 serde 重命名保持一致；集中成常量，避免
/// 「先补默认值再反序列化」这一段里散落字符串字面量。
const TASK_ID_KEY: &str = "TaskID";
const COMMAND_LINE_KEY: &str = "CommandLine";
const DEMON_ID_KEY: &str = "DemonID";
const COMMAND_ID_KEY: &str = "CommandID";

/// 解析 `agent.task` 的任务体。
///
/// 前端固定把四个标量写成字符串，但脚本化调用常用 JSON 数字；这里先把
/// 标量归一成字符串、补齐 `TaskID` / `CommandLine` 的缺省值，最后才反序
/// 列化。这样缺 `DemonID` / `CommandID` 时会得到指名道姓的错误，而不是
/// serde 的 `missing field` 内部报错。空 `TaskID` 由服务端补号（与旧
/// REST 的 `next_task_id()` 行为一致）。
fn parse_task_info(params: &Value) -> Result<AgentTaskInfo, ToolError> {
    let body = params.get(TASK_INFO_FIELD).filter(|value| value.is_object()).unwrap_or(params);
    let source =
        body.as_object().ok_or_else(|| ToolError::invalid("agent.task 参数必须是 JSON 对象"))?;

    let mut normalized = source.clone();
    // 两个可缺省字段：`TaskID` 由服务端补号，`CommandLine` 允许为空串。
    normalize_task_scalar(&mut normalized, TASK_ID_KEY, "");
    normalize_task_scalar(&mut normalized, COMMAND_LINE_KEY, "");
    // 两个必填字段：先归一成字符串，再按空白校验。
    normalize_task_scalar(&mut normalized, DEMON_ID_KEY, "");
    normalize_task_scalar(&mut normalized, COMMAND_ID_KEY, "");

    let demon_id = normalized.get(DEMON_ID_KEY).and_then(Value::as_str).unwrap_or_default();
    if demon_id.trim().is_empty() {
        return Err(ToolError::invalid("agent.task 缺少 DemonID"));
    }
    let command_id = normalized.get(COMMAND_ID_KEY).and_then(Value::as_str).unwrap_or_default();
    if command_id.trim().is_empty() {
        return Err(ToolError::invalid("agent.task 缺少 CommandID"));
    }

    let mut info: AgentTaskInfo = serde_json::from_value(Value::Object(normalized))
        .map_err(|error| ToolError::invalid(format!("agent.task 参数不合法：{error}")))?;
    if info.task_id.trim().is_empty() {
        info.task_id = next_task_id();
    }

    Ok(info)
}

/// 把任务体里的单个标量字段归一成字符串。
///
/// - 字符串：原样保留；
/// - JSON 数字 / 布尔：转成对应文本（脚本调用常把 `CommandID` 写成 `15`）；
/// - 缺失 / null：填入 `default`；
/// - 对象 / 数组：原样留下，交给 serde 报类型错误，避免静默吞掉坏参数。
fn normalize_task_scalar(object: &mut Map<String, Value>, key: &str, default: &str) {
    match object.get(key) {
        Some(Value::String(_)) => {}
        Some(Value::Number(number)) => {
            object.insert(key.to_owned(), Value::String(number.to_string()));
        }
        Some(Value::Bool(flag)) => {
            object.insert(key.to_owned(), Value::String(flag.to_string()));
        }
        Some(Value::Null) | None => {
            object.insert(key.to_owned(), Value::String(default.to_owned()));
        }
        Some(_) => {}
    }
}

/// 会话命令 `agent.task`：把前端构造的完整任务体直接入队。
///
/// 文件浏览、进程列表这类命令需要保留 `Command` / `SubCommand` /
/// `Arguments` 三段；`CoreCommand::AgentExec` 只带命令行字符串，会把这三段
/// 丢掉，因此单独开一条通道原样透传 `AgentTaskInfo`。
async fn task(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let info = parse_task_info(params)?;
    let agent_id = parse_agent_or_invalid(&info.demon_id)?;
    let agent_hex = demon_id_hex(agent_id);
    let task_id = info.task_id.clone();
    let command_id = info.command_id.clone();

    let queued_jobs = enqueue_task(core, info).await?;
    info!(
        agent_id = %agent_hex,
        task_id = %task_id,
        command_id = %command_id,
        queued_jobs,
        "agent task 已入队"
    );

    Ok(json!({
        "agent_id": agent_hex,
        "task_id": task_id,
        "queued_jobs": queued_jobs
    }))
}

/// 读取 agent 的 `id` 参数并解析成注册表键。
///
/// 工具层已经把数字形式的 agent id 归一成 8 位大写十六进制字符串；
/// 这里只接受字符串，避免同一条命令出现两套解析分支。
fn param_agent_id(params: &Value) -> Result<u32, ToolError> {
    let raw = params
        .get(AGENT_ID_PARAM)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{AGENT_ID_PARAM}`")))?;
    parse_agent_or_invalid(raw)
}

/// 读取可选整数参数（JSON 数字与数字字符串两种形态都接受）。
///
/// 旧前端把 `since` 当字符串传过；统一吃下，避免同一语义因序列化差异被拒。
fn param_opt_i64(params: &Value, key: &str) -> Option<i64> {
    let value = params.get(key)?;
    value.as_i64().or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
}

/// 读取可选无符号整数参数（JSON 数字与数字字符串两种形态都接受）。
fn param_opt_u64(params: &Value, key: &str) -> Option<u64> {
    let value = params.get(key)?;
    value.as_u64().or_else(|| value.as_str().and_then(|text| text.trim().parse::<u64>().ok()))
}

/// 读取某台 agent 已落库的回连输出，形状对齐旧 `GET /agents/{id}/output`。
///
/// `since` 是游标：只返回 id 大于它的新应答，调用方按需轮询即可，
/// 不需要每次重拉全量。
async fn output(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = param_agent_id(params)?;
    let agent_hex = demon_id_hex(agent_id);
    if core.agents.get(agent_id).await.is_none() {
        return Err(ToolError::not_found(format!("agent {agent_hex} 不存在")));
    }

    let since = param_opt_i64(params, OUTPUT_SINCE_FIELD);
    let responses =
        core.db.agent_responses().list_for_agent_since(agent_id, since).await.map_err(|error| {
            ToolError::api(RESPONSES_READ_FAILED, format!("读取 agent 应答失败：{error}"))
        })?;

    let entries: Vec<Value> = responses.iter().map(output_entry).collect();
    Ok(json!({ "total": entries.len(), "entries": entries }))
}

/// 把一条已落库应答压成旧 REST 的 `AgentOutputEntry` 形状。
fn output_entry(record: &AgentResponseRecord) -> Value {
    // Demon 把退出码塞在 `extra.ExitCode`；缺这个键说明该条不是命令收尾消息。
    // 保持 `null` 而不是省略字段，让调用方能区分「退出码 0」和「没有退出码」。
    let exit_code = record
        .extra
        .as_ref()
        .and_then(|extra| extra.get(EXIT_CODE_FIELD))
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok());

    json!({
        "id": record.id.unwrap_or_default(),
        "task_id": record.task_id,
        "command_id": record.command_id,
        "request_id": record.request_id,
        "response_type": record.response_type,
        "message": record.message,
        "output": record.output,
        "command_line": record.command_line,
        "operator": record.operator,
        "received_at": record.received_at,
        "exit_code": exit_code,
    })
}

/// 读取某台 agent 最近的收发原始帧，供排障与协议比对。
async fn packet_ring(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = param_agent_id(params)?;
    let agent_hex = demon_id_hex(agent_id);
    if core.agents.get(agent_id).await.is_none() {
        return Err(ToolError::not_found(format!("agent {agent_hex} 不存在")));
    }

    // 默认 5 帧、上限 20 帧，与旧调试端点的 query 归一化一致；
    // 0 允许通过（环为空），调用方只看结构时不必伪造帧数。
    let requested = param_opt_u64(params, PACKET_RING_N_FIELD)
        .unwrap_or_else(|| u64::try_from(DEFAULT_RING_FRAMES).unwrap_or(u64::MAX))
        .min(u64::try_from(MAX_RING_FRAMES).unwrap_or(u64::MAX));
    let n = u8::try_from(requested).unwrap_or(u8::MAX);

    let frames = core.agents.packet_ring_snapshot(agent_id, n).await;
    let frames: Vec<Value> = frames
        .iter()
        .map(|frame| {
            json!({
                "direction": frame.direction.as_str(),
                "seq": frame.seq,
                // 旧端点用小写十六进制；排障时贴进 Wireshark 不用再转大小写。
                "bytes_hex": bytes_to_hex(&frame.bytes),
            })
        })
        .collect();

    Ok(json!({ "agent_id": agent_hex, "n": n, "frames": frames }))
}

/// 把原始字节渲染成小写十六进制，与旧 `bytes_to_hex` 逐字节 `{byte:02x}` 一致。
fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(HEX_CHARS_PER_BYTE));
    for byte in bytes {
        out.push(HEX_DIGITS[usize::from(byte >> HEX_NIBBLE_SHIFT)]);
        out.push(HEX_DIGITS[usize::from(byte & HEX_LOW_NIBBLE_MASK)]);
    }
    out
}

/// 分组命令：v2 单机单用户没有 operator / RBAC，分组与访问控制一并废除。
///
/// 保持旧实现的失败顺序：先校验 `id`，再报「已废除」，避免把参数错误
/// 掩盖成功能问题。
fn removed_groups(command: &str, params: &Value) -> Result<Value, ToolError> {
    let agent_hex = demon_id_hex(param_agent_id(params)?);
    Err(ToolError::api(
        NOT_SUPPORTED_CODE,
        format!("{command} 在 v2 已废除（agent {agent_hex}）：单机单用户没有分组 / RBAC"),
    ))
}
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{parse_kill_mode, parse_task_info};

    /// 平铺任务体：空 `TaskID` 补号，三段式字段原样保留。
    #[test]
    fn task_body_is_parsed_and_task_id_filled() {
        let info = parse_task_info(&json!({
            "TaskID": "",
            "CommandID": "15",
            "CommandLine": "ls .",
            "DemonID": "0000002A",
            "Command": "fs",
            "SubCommand": "dir",
            "Arguments": ".;false;false;false"
        }))
        .unwrap();

        assert_eq!(info.command_id, "15");
        assert_eq!(info.command.as_deref(), Some("fs"));
        assert_eq!(info.sub_command.as_deref(), Some("dir"));
        assert_eq!(info.arguments.as_deref(), Some(".;false;false;false"));
        assert_eq!(info.task_id.len(), 8, "TaskID 应补成 8 位十六进制");
    }

    /// 缺关键字段时在入队前就报参数错误。
    #[test]
    fn task_body_requires_demon_and_command_id() {
        let error = parse_task_info(&json!({ "CommandID": "15" })).unwrap_err();
        assert!(error.to_string().contains("DemonID"));

        let error = parse_task_info(&json!({ "DemonID": "0000002A" })).unwrap_err();
        assert!(error.to_string().contains("CommandID"));
    }

    /// 脚本调用常把 `DemonID` / `CommandID` 写成数字，归一后应正常解析。
    #[test]
    fn numeric_scalar_fields_are_coerced() {
        let info = parse_task_info(&json!({ "DemonID": 42, "CommandID": 4112 })).unwrap();
        assert_eq!(info.demon_id, "42");
        assert_eq!(info.command_id, "4112");
        assert_eq!(info.command_line, "");
    }

    /// 历史包裹形态 `{"task": {...}}` 也接受。
    #[test]
    fn nested_task_object_is_accepted() {
        let info = parse_task_info(&json!({
            "task": {
                "CommandID": "2510",
                "DemonID": "2A",
                "CommandLine": "screenshot"
            }
        }))
        .unwrap();

        assert_eq!(info.command_id, "2510");
        assert_eq!(info.demon_id, "2A");
    }

    /// `agent.kill` 的 mode 解析：显式值优先，空串 / 缺省回落 `force` 开关。
    ///
    /// 与 Tauri 薄壳 `master/src-tauri/src/commands/agents.rs` 的旧实现保持
    /// 同语义，避免同一条命令在两个入口得到不同的终止强度。
    #[test]
    fn kill_mode_prefers_explicit_value() {
        let cases = [
            (Some("graceful"), Some(true), "graceful", "显式值优先于 force"),
            (Some("FORCE"), None, "force", "大小写不敏感"),
            (Some(" Deregister "), None, "deregister", "两侧空白被去掉"),
            (None, Some(true), "force", "缺省 mode 看 force"),
            (Some(""), Some(true), "force", "空串等价于缺省"),
            (None, None, "graceful", "两者都没有按 graceful"),
            (None, Some(false), "graceful", "force=false 不升级"),
        ];

        for (mode, force, expected, label) in cases {
            let resolved = parse_kill_mode(mode, force)
                .unwrap_or_else(|error| panic!("{label}：意外报错 {error:?}"));
            assert_eq!(resolved.as_str(), expected, "{label}");
        }
    }

    /// 不认识的 mode 必须当场报参数错误，不能静默降级成更危险的动作。
    #[test]
    fn kill_mode_rejects_unknown_value() {
        let error = parse_kill_mode(Some("nuke"), None).expect_err("未知 mode 必须报错");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("nuke"), "错误说明必须带原值：{}", error.message);
    }
}
