//! Phantom library surface for tests and alternate entrypoints.

pub mod agent;
mod command;
pub mod config;
pub mod ecdh;
pub mod error;
pub(crate) mod kerberos;
mod parser;
pub mod protocol;
pub mod sleep_obfuscate;
pub mod transport;

pub use agent::PhantomAgent;
pub use config::PhantomConfig;
pub use error::PhantomError;
pub use sleep_obfuscate::SleepMode;

/// Wayland 截图隐藏子命令：由 `main` 在加载配置之前调用。
///
/// 返回 `None` 表示本次不是截图子进程调用；`Some(code)` 表示截图已完成，
/// 进程应按该退出码结束。
pub fn run_wayland_screenshot_helper() -> Option<i32> {
    command::run_wayland_screenshot_helper()
}
