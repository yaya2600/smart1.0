//! Core Phantom agent type and submodule facade.

mod builder;
mod job_queue;
mod metadata;
mod run_loop;
mod session_recovery;
mod transport;

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use red_cell_common::crypto::AgentCryptoMaterial;

/// 热交互突发窗口（秒）：收到非空任务后的前 10 秒内降到 `HOT_INTERACTIVE_SLEEP_MS`，
/// 让 Linux 终端与文件浏览响应接近实时。
pub(super) const HOT_INTERACTIVE_WINDOW: Duration = Duration::from_secs(10);
/// 热交互窗口内的极速回连间隔（毫秒）。
pub(super) const HOT_INTERACTIVE_SLEEP_MS: u64 = 80;
/// 交互式突发窗口（秒）：10~30 秒平滑回落到 `INTERACTIVE_SLEEP_MS`，30 秒后恢复基线休眠。
pub(super) const INTERACTIVE_BURST_WINDOW: Duration = Duration::from_secs(30);
/// 交互式温窗口内的回连间隔（毫秒）。
pub(super) const INTERACTIVE_SLEEP_MS: u64 = 300;
/// 文件上传或下载进行中的极速回连间隔（毫秒），消除大文件分块之间的空闲等待。
pub(super) const ACTIVE_TRANSFER_SLEEP_MS: u64 = 20;

use crate::command::PhantomState;
use crate::config::PhantomConfig;
use crate::ecdh::EcdhSession;
use crate::transport::HttpTransport;

/// Running Phantom session state.
#[derive(Debug)]
pub struct PhantomAgent {
    pub(super) agent_id: u32,
    pub(super) raw_crypto: AgentCryptoMaterial,
    pub(super) session_crypto: AgentCryptoMaterial,
    pub(super) config: PhantomConfig,
    pub(super) transport: HttpTransport,
    /// Shared monotonic CTR block offset, mirroring the server's single offset.
    ///
    /// Both encrypt (send) and decrypt (recv) operations use and advance this
    /// single counter, matching the teamserver's `AgentEntry::ctr_block_offset`.
    pub(super) ctr_offset: u64,
    /// Monotonic sequence counter for server-side replay protection.
    ///
    /// Prepended as 8 LE bytes to every callback payload before encryption.
    /// Starts at 1; the teamserver rejects any callback with seq ≤ last_seen_seq.
    pub(super) callback_seq: u64,
    pub(super) state: PhantomState,
    /// Active ECDH session when `listener_pub_key` is set in config.
    ///
    /// When `Some`, all post-registration traffic uses AES-256-GCM session
    /// packets instead of the legacy Demon AES-CTR wire format.
    pub(super) ecdh_session: Option<EcdhSession>,
    /// 最近一次收到非空业务任务的单调时钟时刻；用于 30 秒交互式自适应加速。
    pub(super) last_task_at: Option<Instant>,
}

impl PhantomAgent {
    /// 记录一次非空业务任务到达，开启或刷新 30 秒交互式快速心跳窗口。
    pub(super) fn mark_interactive_activity(&mut self) {
        self.last_task_at = Some(Instant::now());
    }

    /// 计算当前应生效的交互/传输加速睡眠上限（毫秒）；空闲时返回 `None` 走配置基线。
    ///
    /// 与 Specter 对齐的三档平滑回落：
    /// 1. 有活跃文件上传（`mem_files` 非空）或下载（`downloads` 非空）→ 20 ms；
    /// 2. 收到真实任务 10 秒内（热交互）→ 80 ms；
    /// 3. 收到真实任务 10~30 秒内（温交互）→ 300 ms。
    pub(super) fn adaptive_sleep_cap_ms(&self) -> Option<u64> {
        if self.state.has_active_transfers() {
            return Some(ACTIVE_TRANSFER_SLEEP_MS);
        }
        let elapsed = self.last_task_at?.elapsed();
        if elapsed < HOT_INTERACTIVE_WINDOW {
            Some(HOT_INTERACTIVE_SLEEP_MS)
        } else if elapsed < INTERACTIVE_BURST_WINDOW {
            Some(INTERACTIVE_SLEEP_MS)
        } else {
            None
        }
    }

    /// Return the current random agent identifier.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn agent_id(&self) -> u32 {
        self.agent_id
    }

    /// Return the current shared monotonic CTR block offset.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn ctr_offset(&self) -> u64 {
        self.ctr_offset
    }

    /// Return the next sequence number that will be used in the next callback packet.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn callback_seq(&self) -> u64 {
        self.callback_seq
    }

    /// Return the current configured sleep delay in milliseconds.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn sleep_delay_ms(&self) -> u32 {
        self.config.sleep_delay_ms
    }
}
