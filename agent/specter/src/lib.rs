//! Specter library surface for tests and alternate entrypoints.

// Rust 2024: the body of `unsafe fn` is not an implicit `unsafe` block; Win32/NT
// FFI call sites are therefore dense. Nesting a redundant `unsafe { }` around
// every syscall in every `unsafe fn` would add no safety signal; allow here.
#![allow(unsafe_op_in_unsafe_fn)]

pub mod agent;
pub mod beacon_api;
pub mod bof_context;
pub mod bof_net;
pub mod bof_transport;
pub mod coffeeldr;
pub mod config;
pub mod dispatch;
pub mod download;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod dynapi;
pub mod ecdh;
pub mod error;
pub mod file_log;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod fresh_ntdll;
pub mod job;
#[cfg(any(test, not(windows)))]
pub mod kerberos;
pub mod metadata;
pub mod nativecall;
pub mod platform;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod plugin;
pub mod protocol;
pub mod screen;
pub mod singleton;
pub mod sleep_obf;
pub mod spoof;
pub mod strhash;
pub mod syscall;
pub mod token;
pub mod transport;

pub use agent::SpecterAgent;
pub use config::SpecterConfig;
pub use error::SpecterError;
