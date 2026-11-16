//! 会话失效后的自动重注册。
//!
//! master 重启会重建 `ts_ecdh_sessions` 表，旧的 `connection_id` 随即查不到；
//! DEMON_INIT 的共享 CTR 也会从零重新开始。若代理只把心跳失败当作普通错误
//! 继续重试，就会一直用已经不存在的会话发包，服务端只能把密文当无效包丢弃，
//! 代理看起来在线，实际永久失联。
//!
//! 本模块把「连续失败 → 清空本地会话状态 → 重新注册」固化成一条路径，
//! 并保证注册阶段永不放弃：kill date 是唯一允许主动退出的条件。

use std::time::Duration;

use tracing::{info, warn};

use super::PhantomAgent;

/// 连续多少次心跳/取任务失败后判定会话失效并重新注册。
///
/// 取 3：单次失败可能只是网络抖动或服务端瞬时繁忙，连续 3 次（默认睡眠
/// 间隔下约 3 个心跳周期）足以排除偶发失败，又能让 master 重启后的恢复
/// 在一个心跳周期内完成。
pub(super) const SESSION_FAILURE_STREAK_LIMIT: u32 = 3;

/// 重新注册失败后的首次退避等待，单位毫秒。
///
/// 与 Specter 的恢复链路保持同一取值（400 ms）：首次重试足够快，
/// 又不至于把失败的注册请求打成忙轮询。
pub(super) const RECOVERY_BACKOFF_START_MS: u64 = 400;

/// 重新注册退避的上限，单位毫秒。
///
/// 服务端长时间不可用时，代理每分钟最多尝试约 7 次注册，不会形成明显的
/// 扫描特征；服务端恢复后最迟 8 s 内就能完成重注册。
pub(super) const RECOVERY_BACKOFF_MAX_MS: u64 = 8_000;

impl PhantomAgent {
    /// 清空所有依赖「旧会话」的本地状态，回到刚启动时的待注册状态。
    ///
    /// 只重置能重新协商的三个字段：
    /// - `ecdh_session`：旧 `connection_id` 已不在服务端表里，必须丢弃；
    /// - `ctr_offset`：新注册会重新同步共享 CTR，保留旧偏移会解不出包；
    /// - `callback_seq`：新会话的 seq 从 1 重新计，服务端按会话独立判重。
    pub(super) fn reset_session_state(&mut self) {
        self.ecdh_session = None;
        self.ctr_offset = 0;
        self.callback_seq = 1;
    }

    /// 判定会话已失效后的恢复动作：清状态、重新注册、回到主循环。
    ///
    /// 主循环连续失败达到阈值时调用；注册成功返回后由调用方继续下一轮心跳。
    pub(super) async fn recover_session(&mut self) {
        warn!(
            agent_id = format_args!("0x{:08X}", self.agent_id),
            "session appears dead — discarding local crypto state and re-registering"
        );
        self.reset_session_state();
        self.register_with_retry().await;
    }

    /// 判断含本次在内的连续失败次数是否已达到重新注册阈值。
    pub(super) fn session_failure_limit_reached(streak: u32) -> bool {
        streak >= SESSION_FAILURE_STREAK_LIMIT
    }

    /// 无限重试注册，直到成功或命中 kill date。
    ///
    /// 旧实现是「3 次后退回错误让进程退出」，一次 master 重启就会变成永久
    /// 失联。注册失败只说明服务端暂时不可达（或旧会话已失效），代理应留在
    /// 原地按指数退避重试；每次重试前都检查 kill date，命中即干净退出。
    ///
    /// 退避用 `tokio::time::sleep` 而不是 `blocking_sleep`：注册阶段没有
    /// mprotect 的 PROT_NONE 窗口，异步睡眠不会与单线程 runtime 冲突，
    /// 也不会阻塞 runtime 上的其它任务。
    pub(super) async fn register_with_retry(&mut self) {
        let mut backoff_ms = RECOVERY_BACKOFF_START_MS;
        loop {
            if self.kill_date_elapsed() {
                info!(
                    agent_id = format_args!("0x{:08X}", self.agent_id),
                    kill_date = ?self.config.kill_date,
                    "kill date reached during registration; giving up"
                );
                return;
            }

            // 两条注册路径互斥：配了 listener_pub_key 走 ECDH，否则走 DEMON_INIT。
            let ecdh_mode = self.config.listener_pub_key.is_some();
            let mode_name = if ecdh_mode { "ECDH" } else { "DEMON_INIT" };
            let result = if ecdh_mode {
                self.ecdh_init_handshake().await
            } else {
                self.init_handshake().await
            };

            match result {
                Ok(()) => {
                    info!(
                        agent_id = format_args!("0x{:08X}", self.agent_id),
                        mode = mode_name,
                        "registration complete — entering main loop"
                    );
                    return;
                }
                Err(error) => {
                    warn!(
                        agent_id = format_args!("0x{:08X}", self.agent_id),
                        mode = mode_name,
                        backoff_ms,
                        %error,
                        "registration failed — retrying"
                    );
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(RECOVERY_BACKOFF_MAX_MS);
                }
            }
        }
    }
}
