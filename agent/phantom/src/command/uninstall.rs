//! `CommandUninstall`（3010）：清理持久化 → 删除自身 → 退出。
//!
//! 与 Specter 的 Windows 实现不同，Linux 允许直接 unlink 正在运行的可执行文件：
//! 进程继续使用已经打开的 inode，目录项立即消失，因此这里不需要
//! 「延迟 + 派生 cmd」那套自删除方案。
//!
//! 载荷格式（全部小端，共 8 字节，可截断）：
//! `[flags: u32][delay_seconds: u32]`
//! - `flags` 位：1=清持久化、2=删自身、4=回包后退出；
//! - `delay_seconds` 仅为与 Windows Agent 复用同一份载荷格式而保留，
//!   Linux 侧立即 unlink，不等待；上限 60 秒。
//!
//! 语义与 Specter 对齐：单项失败不阻断后续，全部尝试后汇总回包；
//! 只要存在失败项就保持进程存活，方便操作员修正后重发。

use std::fs;

use tracing::{info, warn};

use crate::error::PhantomError;

use super::PhantomState;
use super::persist;
use super::types::PendingCallback;

/// 位 0：清理 Phantom 安装过的全部持久化项。
pub(super) const FLAG_REMOVE_PERSISTENCE: u32 = 1 << 0;

/// 位 1：删除当前正在运行的可执行文件。
pub(super) const FLAG_DELETE_SELF: u32 = 1 << 1;

/// 位 2：把汇总结果回包给 teamserver 后退出进程。
pub(super) const FLAG_EXIT_AFTER: u32 = 1 << 2;

/// 默认动作掩码：清持久化 + 删自身 + 回包后退出。
///
/// 与 Specter 保持一致：只删文件不清持久化，下次登录会被拉起来；
/// 只清持久化不删文件，磁盘上仍留着可执行体。
pub(super) const DEFAULT_UNINSTALL_FLAGS: u32 =
    FLAG_REMOVE_PERSISTENCE | FLAG_DELETE_SELF | FLAG_EXIT_AFTER;

/// 载荷缺省时的自删除延迟，单位：秒（Linux 侧不使用，仅用于日志与协议对齐）。
pub(super) const DEFAULT_DELETE_DELAY_SECONDS: u32 = 3;

/// 自删除延迟上限，单位：秒；与 Specter 的 `MAX_DELETE_DELAY_SECONDS` 一致。
pub(super) const MAX_DELETE_DELAY_SECONDS: u32 = 60;

/// payload 中单个 `u32` 字段的字节数。
const U32_BYTES: usize = 4;

/// 解析后的卸载参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UninstallOptions {
    /// 动作位掩码；每一位的含义见本模块顶部常量。
    pub(super) flags: u32,
    /// 删除自身前的等待秒数；已钳制到上限。
    pub(super) delay_seconds: u32,
}

/// 从载荷读取一个小端 `u32`；字节不足时返回 `None`。
fn read_u32(payload: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(U32_BYTES)?;
    let bytes = payload.get(offset..end)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// 解析卸载载荷；任何截断都回退到默认值，绝不因为缺字段而拒绝执行。
///
/// 设计取舍：卸载是「尽力清理」动作，载荷缺字段更可能是老版本前端或
/// 手工调试，而不是需要拒绝的异常输入；回退默认值更符合操作员预期。
pub(super) fn parse_uninstall_options(payload: &[u8]) -> UninstallOptions {
    let Some(flags) = read_u32(payload, 0) else {
        return UninstallOptions {
            flags: DEFAULT_UNINSTALL_FLAGS,
            delay_seconds: DEFAULT_DELETE_DELAY_SECONDS,
        };
    };

    let delay_seconds = read_u32(payload, U32_BYTES)
        .map(|value| value.min(MAX_DELETE_DELAY_SECONDS))
        .unwrap_or(DEFAULT_DELETE_DELAY_SECONDS);

    UninstallOptions { flags, delay_seconds }
}

/// 处理 `CommandUninstall`（3010）。
///
/// 执行顺序固定为「清持久化 → 删自身 → 退出」：
/// 先清持久化，即使自删除失败，至少不会在下次登录时复活；
/// 退出放在最后，保证汇总结果已经进入回包队列。
pub(super) fn execute_uninstall(
    request_id: u32,
    payload: &[u8],
    state: &mut PhantomState,
) -> Result<(), PhantomError> {
    let options = parse_uninstall_options(payload);
    info!(
        flags = options.flags,
        delay_seconds = options.delay_seconds,
        "CommandUninstall: starting"
    );

    let mut lines: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    if options.flags & FLAG_REMOVE_PERSISTENCE != 0 {
        let (removed, failed) = persist::remove_all_persistence();
        lines.extend(removed);
        failures.extend(failed);
    } else {
        lines.push("持久化清理：已跳过（flags 未置位）".to_string());
    }

    if options.flags & FLAG_DELETE_SELF != 0 {
        remove_self(&mut lines, &mut failures);
    } else {
        lines.push("自删除：已跳过（flags 未置位）".to_string());
    }

    // 有任何失败就保持进程存活：操作员可以修正环境后重发，而不是丢失会话。
    let exit_after = options.flags & FLAG_EXIT_AFTER != 0 && failures.is_empty();
    if options.flags & FLAG_EXIT_AFTER != 0 {
        lines.push(if exit_after {
            "退出：回包后退出进程".to_string()
        } else {
            "退出：已取消（存在失败项，Agent 保持运行以便重试）".to_string()
        });
    }

    if failures.is_empty() {
        state.queue_callback(PendingCallback::Output { request_id, text: lines.join("\n") });
    } else {
        let mut text = lines.join("\n");
        text.push_str("\n\n失败项：\n");
        text.push_str(&failures.join("\n"));
        state.queue_callback(PendingCallback::Error {
            request_id,
            text: format!("卸载未完全成功：\n{text}"),
        });
    }

    if exit_after {
        // 退出回包排在输出之后：job_queue 按队列顺序发送，
        // batch_contains_exit_callback 只有在 Exit 成功发出后才让主循环结束。
        state.queue_callback(PendingCallback::Exit { request_id, exit_method: 1 });
    }

    Ok(())
}

/// 删除当前可执行文件；失败只记录，不影响其他步骤。
fn remove_self(lines: &mut Vec<String>, failures: &mut Vec<String>) {
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            let message = format!("读取当前可执行文件路径失败：{error}");
            warn!(%message, "uninstall: current_exe failed");
            lines.push("自删除：失败".to_string());
            failures.push(message);
            return;
        }
    };

    match fs::remove_file(&exe) {
        Ok(()) => {
            info!(path = %exe.display(), "uninstall: self-delete succeeded");
            lines.push(format!("自删除：已删除 {}", exe.display()));
        }
        Err(error) => {
            warn!(path = %exe.display(), %error, "uninstall: self-delete failed");
            lines.push("自删除：失败".to_string());
            failures.push(format!("自删除失败：{error}"));
        }
    }
}
