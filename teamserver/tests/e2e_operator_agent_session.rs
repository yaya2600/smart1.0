//! End-to-end integration tests for the operator WebSocket ↔ agent session lifecycle.
//!
//! Modules:
//! - `helpers` — shared profiles, message builders, HTTP listener config helpers
//! - `session` — HTTP listener round-trip, reconnect probe, single-operator fan-out

mod common;

#[path = "e2e_operator_agent_session/helpers.rs"]
mod helpers;

#[path = "e2e_operator_agent_session/session.rs"]
mod session;
