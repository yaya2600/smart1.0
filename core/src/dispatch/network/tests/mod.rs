//! Test suite for `dispatch::network`.
//!
//! Submodules mirror the implementation layout: domain commands in `domain`,
//! session/user commands in `sessions`, share/group commands in `groups`,
//! and error paths in `errors`.

mod common;
mod domain;
mod errors;
mod groups;
mod recon;
mod sessions;
