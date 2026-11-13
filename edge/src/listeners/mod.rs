//! Listener lifecycle management for the teamserver.
//!
//! This module is a thin facade: each concern lives in its own submodule.
//!
//! - [`manager`] — [`ListenerManager`] and its error type, CRUD, profile sync,
//!   TLS hot-reload, and per-protocol runtime spawning.
//! - [`summary`] — [`ListenerSummary`] and [`ListenerMarkRequest`] payload
//!   shapes used by REST and WebSocket responses.
//! - [`rate_limiters`] — sliding-window rate limiters shared across listener
//!   runtimes (Demon init, reconnect probe, unknown-callback rejection).
//! - [`http`] — HTTP runtime and its helpers (including Demon transport
//!   processing and TLS watching).
//! - [`config`] — YAOTL-profile / operator-payload parsing for listener
//!   configurations.
//! - [`events`] — operator-event shapes and mark-action parsing.

mod config;
mod events;
mod http;
mod manager;
mod opsec;
mod rate_limiters;
mod summary;
#[cfg(test)]
mod tests;

pub use config::listener_config_from_operator;
pub use events::{
    ListenerEventAction, action_from_mark, listener_error_event, listener_event_for_action,
    listener_removed_event, operator_requests_start,
};
pub use manager::{ListenerManager, ListenerManagerError};
pub use summary::{ListenerMarkRequest, ListenerSummary};

// Demonstrator/TLS 处理逻辑只在 `http` 子模块内部流转，此处不再对外重导出；
// 只有测试文件通过 `super::super::` 取用 body 预检函数，故单独保留测试期导出。
#[cfg(test)]
pub(crate) use http::collect_body_with_magic_precheck;
pub(crate) use manager::ListenerRuntimeFuture;
pub use rate_limiters::MAX_DEMON_INIT_ATTEMPTS_PER_IP;
pub(crate) use rate_limiters::{
    DEMON_INIT_WINDOW_DURATION, DemonInitRateLimiter, ECDH_REGISTRATION_WINDOW_DURATION,
    EcdhRegistrationRateLimiter, MAX_ECDH_REGISTRATIONS_PER_IP, MAX_RECONNECT_PROBES_PER_AGENT,
    RECONNECT_PROBE_WINDOW_DURATION, ReconnectProbeRateLimiter, UnknownCallbackProbeWarningLimiter,
};

// Test-only re-exports: tests in `listeners::tests::*` reach these through
// `super::super::`, so they must live at the `listeners::` namespace. They are
// not part of the public API and stay behind `cfg(test)`.
#[cfg(test)]
pub(crate) use config::profile_listener_configs;
#[cfg(test)]
pub(crate) use manager::spawn_managed_listener_task;

#[cfg(test)]
use smartlink_core::database::ListenerStatus;

#[cfg(test)]
pub(crate) use events::operator_protocol_name;
#[cfg(test)]
pub(crate) use http::{
    TrustedProxyPeer, cert_mtime, extract_external_ip, is_past_kill_date, parse_trusted_proxy_peer,
    reload_tls_from_files, spawn_cert_file_watcher,
};
#[cfg(test)]
pub(crate) use rate_limiters::{
    MAX_DEMON_INIT_ATTEMPT_WINDOWS, MAX_ECDH_REGISTRATION_WINDOWS, MAX_RECONNECT_PROBE_WINDOWS,
    MAX_UNKNOWN_CALLBACK_PROBE_WARNINGS_PER_SOURCE, UNKNOWN_CALLBACK_PROBE_WARNING_WINDOW_DURATION,
};

#[cfg(test)]
use smartlink_core::MAX_AGENT_MESSAGE_LEN;
