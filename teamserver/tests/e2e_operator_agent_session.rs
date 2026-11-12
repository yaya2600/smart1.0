//! End-to-end integration tests for the operator WebSocket ↔ agent session lifecycle.
//!
//! Modules:
//! - `helpers` — shared profiles, message builders, HTTP listener config helpers
//! - `session` — HTTP listener round-trip, reconnect probe, multi-operator fan-out
//! - `auth`    — RBAC enforcement, auth rejection, and rate-limiter tests

mod common;

#[path = "e2e_operator_agent_session/helpers.rs"]
mod helpers;

#[path = "e2e_operator_agent_session/session.rs"]
mod session;

#[path = "e2e_operator_agent_session/auth.rs"]
mod auth;
