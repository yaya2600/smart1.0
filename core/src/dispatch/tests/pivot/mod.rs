//! Tests for pivot and transfer command families.

mod basic;
mod chain;
mod error;
mod native;

use super::common::*;

use super::super::{CommandDispatchError, CommandDispatcher};
use crate::dispatch::util::CallbackParser;
use crate::dispatch::{BuiltinDispatchContext, DownloadTracker};
use crate::{AgentRegistry, Database, DemonCallbackPackage, EventBus, Job, SocketRelayManager};
use red_cell_common::app_event::AppEvent;
use red_cell_common::demon::{DemonCommand, DemonPivotCommand};
use serde_json::Value;

use super::super::pivot::{
    dispatch_builtin_packages, handle_pivot_callback, handle_pivot_connect_callback,
    handle_pivot_disconnect_callback, handle_pivot_list_callback,
};

pub(super) fn pivot_connect_failure_payload(error_code: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbConnect).to_le_bytes());
    payload.extend_from_slice(&0_u32.to_le_bytes()); // success == 0
    payload.extend_from_slice(&error_code.to_le_bytes());
    payload
}

pub(super) fn pivot_disconnect_failure_payload(child_agent_id: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbDisconnect).to_le_bytes());
    payload.extend_from_slice(&0_u32.to_le_bytes()); // success == 0
    payload.extend_from_slice(&child_agent_id.to_le_bytes());
    payload
}

pub(super) fn pivot_list_payload(entries: &[(u32, &str)]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&u32::from(DemonPivotCommand::List).to_le_bytes());
    for (demon_id, pipe_name) in entries {
        payload.extend_from_slice(&demon_id.to_le_bytes());
        let utf16: Vec<u16> = pipe_name.encode_utf16().collect();
        let utf16_bytes: Vec<u8> = utf16.iter().flat_map(|c| c.to_le_bytes()).collect();
        let len = u32::try_from(utf16_bytes.len()).expect("test data fits in u32");
        payload.extend_from_slice(&len.to_le_bytes());
        payload.extend_from_slice(&utf16_bytes);
    }
    payload
}

pub(super) fn pivot_disconnect_success_payload(child_agent_id: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbDisconnect).to_le_bytes());
    payload.extend_from_slice(&1_u32.to_le_bytes()); // success == 1
    payload.extend_from_slice(&child_agent_id.to_le_bytes());
    payload
}

pub(super) const AGENT_ID: u32 = 0xBEEF_0001;
pub(super) const REQUEST_ID: u32 = 42;

pub(super) fn push_u32(buf: &mut Vec<u8>, val: u32) {
    buf.extend_from_slice(&val.to_le_bytes());
}

/// Append a length-prefixed UTF-16LE string (as `CallbackParser::read_utf16` expects).
pub(super) fn push_utf16(buf: &mut Vec<u8>, s: &str) {
    let words: Vec<u16> = s.encode_utf16().collect();
    let byte_len = (words.len() * 2) as u32;
    push_u32(buf, byte_len);
    for w in &words {
        buf.extend_from_slice(&w.to_le_bytes());
    }
}

/// Build a `CallbackParser` payload with a LE-length-prefixed byte blob.
pub(super) fn length_prefixed_bytes(data: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u32(&mut buf, u32::try_from(data.len()).expect("test data fits in u32"));
    buf.extend_from_slice(data);
    buf
}

/// Build a CommandOutput inner payload (LE length-prefixed UTF-8 string).
pub(super) fn command_output_payload(output: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(
        &u32::try_from(output.len()).expect("test data fits in u32").to_le_bytes(),
    );
    payload.extend_from_slice(output.as_bytes());
    payload
}

pub(super) async fn setup_dispatch_context()
-> (Database, AgentRegistry, EventBus, SocketRelayManager, DownloadTracker) {
    let database = Database::connect_in_memory().await.expect("in-memory DB must succeed");
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::new(16);
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let downloads = DownloadTracker::new(64 * 1024 * 1024);
    (database, registry, events, sockets, downloads)
}

/// 构造经典 pivot 处理器测试用的上下文；Native v3 测试可复用同一入口。
pub(super) fn pivot_test_context<'a>(
    database: &'a Database,
    registry: &'a AgentRegistry,
    events: &'a EventBus,
    sockets: &'a SocketRelayManager,
    downloads: &'a DownloadTracker,
    init_secret_config: crate::DemonInitSecretConfig,
) -> BuiltinDispatchContext<'a> {
    BuiltinDispatchContext {
        registry,
        events,
        database,
        sockets,
        downloads,
        pivot_dispatch_depth: 0,
        max_pivot_chain_depth: crate::dispatch::DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        init_secret_config,
    }
}

/// Build a disconnect callback payload: success (u32 LE) + child_agent_id (u32 LE).
pub(super) fn disconnect_payload(success: u32, child_agent_id: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u32(&mut buf, success);
    push_u32(&mut buf, child_agent_id);
    buf
}
