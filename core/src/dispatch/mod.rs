//! Command routing for parsed Demon callback packages.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use red_cell_common::demon::DemonProtocolError;

use crate::DEFAULT_MAX_DOWNLOAD_BYTES;
use crate::{
    AgentRegistry, DemonCallbackPackage, DemonInitSecretConfig, EventBus, SocketRelayManager,
};

mod assembly;
mod bof_chunks;
mod checkin;
mod clipboard;
mod context;
mod dispatcher;
mod dispatcher_registration;
mod dispatcher_registration_commands;
mod dispatcher_registration_io;
mod dispatcher_runtime;
mod download;
mod error;
mod filesystem;
mod harvest;
mod kerberos;
mod network;
mod output;
mod pivot;
mod process;
mod response;
mod screen_input;
mod screen_stream;
mod screenshot;
mod socket;
mod token;
mod transfer;
pub mod util;

pub use error::CommandDispatchError;

// 分片重组的类型与常量被 assembly 与 dispatcher 注册闭包共用，这里统一转发。
// 用私有 use：子模块经 `super::` 仍能访问，且不会把可见性抬到 crate 级。
// 这些名字只在子模块里经 `super::` 取值，mod.rs 自身不直接引用，故放宽 unused 告警。
#[allow(unused_imports)]
use bof_chunks::{
    BofChunkTracker, SL_CALLBACK_CHUNK, SL_CHUNK_KIND_CLIPBOARD, SL_CHUNK_KIND_FS,
    SL_CHUNK_KIND_HARVEST, SL_CHUNK_KIND_INJECT_DLL, SL_CHUNK_KIND_INJECT_SHELLCODE,
    SL_CHUNK_KIND_INPUT, SL_CHUNK_KIND_MEMFILE, SL_CHUNK_KIND_PROC, SL_CHUNK_KIND_PROC_COMMAND,
    SL_CHUNK_KIND_SCREEN_STREAM, SL_CHUNK_KIND_SCREENSHOT, SL_CHUNK_KIND_SPAWN_DLL,
    SL_CHUNK_KIND_TRANSFER, parse_chunk,
};

// `DownloadTracker` is also used from `listeners/`, so it needs crate-level visibility.
pub use download::DownloadTracker;

// 分片重组表是进程内单例：dispatcher 注册闭包与 agent_tasks 的入队复位
// 必须命中同一张表（见 bof_chunks::global_bof_chunk_tracker）。
pub(crate) use bof_chunks::global_bof_chunk_tracker;

// 屏幕 UDP 的 KCP 数据面要从 crate 根拿到 2515 / 2530 / 2560 / 2600 的原生
// handler，这四个函数原本只在本模块子树内可见，这里按 crate 级转发，避免在
// `screen_udp_kcp_dispatch` 里重抄一遍解析逻辑。
pub(crate) use clipboard::handle_clipboard_callback;
pub(crate) use filesystem::handle_filesystem_callback;
pub(crate) use screen_input::handle_screen_input_callback;
pub(crate) use transfer::handle_mem_file_callback;
pub(crate) use transfer::handle_transfer_callback;

pub use context::DEFAULT_MAX_PIVOT_CHAIN_DEPTH;

// Flatten the context types and constants into this module's namespace so submodules
// can reach them via `super::Foo`.  None of these are used directly within mod.rs itself —
// `BuiltinDispatchContext` and `BuiltinHandlerDependencies` are accessed by `dispatcher.rs`,
// and the `DOTNET_INFO_*` constants are accessed by `assembly.rs`, all via `super::`.
#[allow(unused_imports)]
use context::{
    BuiltinDispatchContext, BuiltinHandlerDependencies, DOTNET_INFO_ENTRYPOINT_EXECUTED,
    DOTNET_INFO_FAILED, DOTNET_INFO_FINISHED, DOTNET_INFO_NET_VERSION, DOTNET_INFO_PATCHED,
};

// Bring all remaining shared types into this module's namespace so submodules can
// reach them via `super::Foo`.  These imports are not used directly within mod.rs
// itself — they exist to flatten the namespace for child modules.
#[allow(unused_imports)]
pub use download::{DOWNLOAD_TRACKER_AGGREGATE_CAP_MULTIPLIER, DownloadState};
#[allow(unused_imports)]
use response::{
    AgentResponseEntry, CredentialCapture, LootContext, SYNTHETIC_ZERO_TASK_ID,
    agent_response_event, agent_response_event_with_extra,
    agent_response_event_with_extra_and_context, agent_response_extra, bool_string,
    broadcast_and_persist_agent_response, broadcast_credential_event,
    context_with_snapshot_task_id, enrich_loot_context_with_request_id, extract_credentials,
    job_state_name, job_type_name, looks_like_credential_line, looks_like_inline_secret,
    looks_like_pwdump_hash, loot_context, loot_new_event, metadata_with_context, non_empty_option,
    parse_optional_kill_date, persist_agent_response_record, persist_credentials_from_output,
    pick_transfer_task_id,
};
#[allow(unused_imports)]
use util::{CallbackParser, win32_error_code_name};

// 采集结果落盘的唯一入口，应用层（Tauri 壳）导入凭据时也要走同一条路径，
// 因此单独对外公开，保证「库里只留路径」这条规则全局一致。
pub use response::insert_loot_record;

/// Byte order used by the agent for inner callback payload fields.
///
/// Demon (legacy Havoc C/ASM) encodes u32/u64 fields as big-endian.
/// Phantom and Specter (Rust agents) encode as little-endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadEndian {
    Le,
    Be,
}

tokio::task_local! {
    pub(crate) static PAYLOAD_ENDIAN: PayloadEndian;
}

type HandlerFuture =
    Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, CommandDispatchError>> + Send>>;
type Handler = dyn Fn(u32, u32, Vec<u8>) -> HandlerFuture + Send + Sync + 'static;

/// Central registry of Demon command handlers keyed by command identifier.
#[derive(Clone)]
pub struct CommandDispatcher {
    handlers: Arc<HashMap<u32, Arc<Handler>>>,
    pub downloads: DownloadTracker,
}

impl std::fmt::Debug for CommandDispatcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut commands = self.handlers.keys().copied().collect::<Vec<_>>();
        commands.sort_unstable();
        formatter.debug_struct("CommandDispatcher").field("registered_commands", &commands).finish()
    }
}

impl Default for CommandDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
