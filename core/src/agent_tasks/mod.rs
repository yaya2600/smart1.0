//! Agent 任务编码与派发。
//!
//! 本模块从原 teamserver 的 `websocket` 层抽出：去掉 WebSocket 会话、
//! 操作员鉴权与广播外壳，只保留「操作台消息 → Demon job 序列」的业务链路，
//! 供 master 单进程直接调用。
//!
//! Demon 协议编码（command id、payload 字段顺序、字节序）与原实现保持
//! 一字节一致，任何改动都属于协议破坏。

mod agents;
mod bof;
pub mod command_enc;
pub mod upload;

pub use agents::{execute_agent_task, handle_agent_remove};
pub use bof::build_bof_jobs;
pub use command_enc::{
    build_jobs, filesystem_subcommand, flat_info_string, flat_info_string_from_extra,
    is_exit_command, is_teamserver_note_command, note_from_task, parse_agent_id, required_string,
    socket_command,
};
pub use upload::{
    build_memfile_chunk_job, build_upload_final_job, build_upload_jobs, upload_content,
    upload_remote_path,
};

use thiserror::Error;

/// agent 命令编码/派发失败的原因。
///
/// 每个变体都对应操作台输入的一个具体非法分支；错误文本会原样回显到 UI
/// 或 AI 工具层，因此字段名与取值保持原样，便于调用方定位是哪个参数出错。
#[derive(Debug, Error)]
pub enum AgentCommandError {
    /// agent id 不是合法的十六进制 u32。
    #[error("invalid agent id `{agent_id}`")]
    InvalidAgentId { agent_id: String },
    /// 消息里完全缺少 agent id。
    #[error("agent id is required")]
    MissingAgentId,
    /// 备注命令缺少备注正文。
    #[error("agent note is required")]
    MissingNote,
    /// 备注正文超过长度上限。
    #[error("agent note is too long: {length} bytes (limit {limit})")]
    NoteTooLong { length: usize, limit: usize },
    /// agent 下线消息缺少可解析的 AgentID/DemonID。
    #[error("unsupported agent remove payload")]
    InvalidRemovePayload,
    /// command id 不是合法十进制 u32。
    #[error("invalid numeric command id `{command_id}`")]
    InvalidCommandId { command_id: String },
    /// 缺少必需字段。
    #[error("missing required field `{field}`")]
    MissingField { field: &'static str },
    /// 布尔字段解析失败。
    #[error("invalid boolean field `{field}`: `{value}`")]
    InvalidBooleanField { field: String, value: String },
    /// 数值字段解析失败。
    #[error("invalid numeric field `{field}`: `{value}`")]
    InvalidNumericField { field: String, value: String },
    /// base64 字段解码失败。
    #[error("invalid base64 field `{field}`: {message}")]
    InvalidBase64Field { field: String, message: String },
    /// 不支持的 proc 子命令。
    #[error("unsupported process subcommand `{subcommand}`")]
    UnsupportedProcessSubcommand { subcommand: String },
    /// 不支持的 filesystem 子命令。
    #[error("unsupported filesystem subcommand `{subcommand}`")]
    UnsupportedFilesystemSubcommand { subcommand: String },
    /// 不支持的 token 子命令。
    #[error("unsupported token subcommand `{subcommand}`")]
    UnsupportedTokenSubcommand { subcommand: String },
    /// 不支持的 socket 子命令。
    #[error("unsupported socket subcommand `{subcommand}`")]
    UnsupportedSocketSubcommand { subcommand: String },
    /// 不支持的 kerberos 子命令。
    #[error("unsupported kerberos subcommand `{subcommand}`")]
    UnsupportedKerberosSubcommand { subcommand: String },
    /// task id 不是合法十六进制。
    #[error("invalid hex task id `{task_id}`")]
    InvalidTaskId { task_id: String },
    /// 不支持的注入方式。
    #[error("unsupported injection way `{way}`")]
    UnsupportedInjectionWay { way: String },
    /// 不支持的注入技术。
    #[error("unsupported injection technique `{technique}`")]
    UnsupportedInjectionTechnique { technique: String },
    /// 命令号既不是已知 Demon 命令，也没有原始 payload。
    #[error(
        "unsupported command id {command_id}: not a recognized Demon command and no raw payload provided"
    )]
    UnsupportedCommandId { command_id: u32 },
    /// 2600 输入批次不符合协议（标签、事件数、坐标或文本长度越界）。
    #[error("invalid input batch: {message}")]
    InvalidInputBatch { message: String },
    /// 2610 剪切板请求不符合协议（未知 op、Get 携带文本、长度越界等）。
    #[error("invalid clipboard request: {message}")]
    InvalidClipboardRequest { message: String },
    /// 20 号（InlineExecute）BOF 请求不符合约定（缺 BOF、超限、非法 flags 等）。
    #[error("invalid BOF request: {message}")]
    InvalidBofRequest { message: String },
    /// 不支持的进程架构。
    #[error("unsupported process architecture `{arch}`")]
    UnsupportedArchitecture { arch: String },
    /// 进程创建参数格式错误。
    #[error("invalid process create arguments: expected `state;verbose;piped;program;base64_args`")]
    InvalidProcessCreateArguments,
    /// 下层注册表/数据库错误。
    #[error(transparent)]
    Teamserver(#[from] crate::TeamserverError),
    /// Socket 中继错误。
    #[error(transparent)]
    SocketRelay(#[from] crate::sockets::SocketRelayError),
}
