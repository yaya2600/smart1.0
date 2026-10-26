//! 单轮执行护栏：迭代上限、重复调用检测、中断与“插话”队列。
//!
//! 借鉴 claw-code 的 `runtime/src/conversation.rs`（`TurnInterruptSignal` /
//! `TurnControlSignal` / `max_iterations` 检查顺序）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 为什么单独成模块：AI 操作员最常见的两种失控不是“乱执行命令”，
//! 而是**原地打转**（同一个工具、同样的参数反复调用）和**停不下来**
//! （迭代次数无上限）。这两类问题都不该靠提示词约束，必须由代码兜底。
//!
//! 设计要点：
//! - 重复调用按“连续相同”计数，换了参数就清零，避免误伤正常的重试；
//! - 中断是“粘性”的：一旦置位，后续每一步都应先检查并尽快收尾；
//! - 插话（steering）是队列：人可以在模型跑一轮的过程中追加一句话，
//!   模型在下一个迭代边界取走，而不是打断当前工具调用。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::approval::{canonical_args, sha256_hex};

/// 默认单轮最大迭代次数：40 次足够完成一次多步排查，又不会无限跑。
pub const DEFAULT_MAX_ITERATIONS: u32 = 40;
/// 同一调用连续出现该次数即判定为死循环。
pub const DEFAULT_MAX_REPEATED_CALLS: u32 = 3;
/// 签名里分隔工具名与参数的分隔符，防止 `ab` + `c` 与 `a` + `bc` 撞车。
const SIGNATURE_SEPARATOR: char = '\u{0}';
/// 违规错误码前缀，供 CLI / MCP 的稳定错误码映射使用。
const CODE_LOOP_LIMIT: &str = "LOOP_LIMIT";
/// 重复调用错误码。
const CODE_REPEATED_CALL: &str = "REPEATED_CALL";
/// 用户中断错误码（与“工具执行失败”区分开）。
const CODE_INTERRUPTED: &str = "INTERRUPTED";

/// 护栏违规。属于“必须停下”的状态，不重试。
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum LoopViolation {
    /// 迭代次数超过上限。
    #[error("迭代次数超过上限（{limit} 次），已停止继续执行")]
    MaxIterations {
        /// 配置的上限值，错误信息里要原样带出，便于对照配置。
        limit: u32,
    },
    /// 连续相同调用，疑似死循环。
    #[error("工具 {tool} 连续 {repeats} 次收到完全相同的参数，疑似死循环")]
    RepeatedCall {
        /// 触发的工具名。
        tool: String,
        /// 连续次数。
        repeats: u32,
    },
    /// 用户主动中断。
    #[error("本轮已被用户中断")]
    Interrupted,
}

impl LoopViolation {
    /// 稳定错误码字符串，写入 CLI 的 `error` 字段。
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::MaxIterations { .. } => CODE_LOOP_LIMIT,
            Self::RepeatedCall { .. } => CODE_REPEATED_CALL,
            Self::Interrupted => CODE_INTERRUPTED,
        }
    }

    /// 是否值得重试。三类都是确定性状态，一律不重试。
    #[must_use]
    pub const fn retryable(&self) -> bool {
        false
    }
}

/// 一次“取插话”的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnDecision {
    /// 队列为空且未要求收尾：继续下一轮。
    Continue,
    /// 拿到了人的追加指令：本轮结束后按这句话调整方向。
    Steer(String),
    /// 应该收尾：用户已中断或已关闭本轮。
    Finish,
}

/// 跨线程共享的中断 / 插话信号。
///
/// 用 `Arc` 是因为 UI 线程（或信号处理线程）与执行线程需要同时持有；
/// 用 `AtomicBool` + `Mutex<VecDeque>` 是因为这里只做“轻量标志位”，
/// 不值得引入 channel 的生命周期管理。
#[derive(Debug, Clone, Default)]
pub struct TurnControl {
    /// 用户中断标志，粘性置位，不清除。
    interrupted: Arc<AtomicBool>,
    /// 本轮已关闭：不再接受新的插话。
    closed: Arc<AtomicBool>,
    /// 待消费的插话队列，先进先出。
    steering: Arc<Mutex<VecDeque<String>>>,
}

impl TurnControl {
    /// 新建一个干净的信号组。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 置位中断标志。重复调用无副作用。
    pub fn interrupt(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
    }

    /// 是否已被中断。
    #[must_use]
    pub fn is_interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// 关闭本轮：拒绝后续插话，并视为应尽快收尾。
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// 本轮是否已关闭。
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// 追加一条插话；本轮已关闭或已中断时拒绝入队。
    ///
    /// 返回 `false` 表示这条插话不会再被消费，调用方应提示用户“已停止，请重新发起”。
    pub fn push_steering(&self, message: impl Into<String>) -> bool {
        if self.is_closed() {
            return false;
        }
        let message = message.into();
        if message.trim().is_empty() {
            return false;
        }
        self.lock_steering().push_back(message);
        true
    }

    /// 取出最早的一条插话（FIFO），没有则返回 `None`。
    pub fn take_steering(&self) -> Option<String> {
        self.lock_steering().pop_front()
    }

    /// 取走全部插话，按入队顺序返回。
    pub fn drain_steering(&self) -> Vec<String> {
        self.lock_steering().drain(..).collect()
    }

    /// 队列长度，供 UI 显示“有 N 条待处理指令”。
    #[must_use]
    pub fn pending_steering(&self) -> usize {
        self.lock_steering().len()
    }

    /// 迭代边界的统一判定：先看是否该收尾，再看有没有插话。
    ///
    /// 顺序很重要——已中断的轮次不应该再消费新指令，否则会出现
    /// “用户点了停止，模型却还拿着新指令继续跑”的错乱。
    pub fn next_decision(&self) -> TurnDecision {
        if self.is_interrupted() || self.is_closed() {
            return TurnDecision::Finish;
        }
        match self.take_steering() {
            Some(message) => TurnDecision::Steer(message),
            None => TurnDecision::Continue,
        }
    }

    /// 加锁并容忍锁中毒：中毒说明另一个线程 panic 过，
    /// 但队列本身仍是有效数据，这里选择继续用而不是二次 panic。
    fn lock_steering(&self) -> MutexGuard<'_, VecDeque<String>> {
        self.steering.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 单轮执行护栏。
///
/// 典型用法：每轮开始 `begin_iteration()`，每次工具调用前 `record_call()`，
/// 工具返回后可选地 `control().next_decision()` 判断是否继续。
#[derive(Debug, Clone)]
pub struct LoopGuard {
    /// 最大迭代次数。
    max_iterations: u32,
    /// 连续相同调用上限。
    max_repeated_calls: u32,
    /// 已经开始的迭代数。
    iterations: u32,
    /// 上一次调用的签名（工具名 + 参数哈希）。
    last_signature: Option<String>,
    /// 当前签名已连续出现的次数。
    repeated_calls: u32,
    /// 共享中断 / 插话信号。
    control: TurnControl,
}

impl Default for LoopGuard {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ITERATIONS, DEFAULT_MAX_REPEATED_CALLS)
    }
}

impl LoopGuard {
    /// 按指定上限构造。
    #[must_use]
    pub fn new(max_iterations: u32, max_repeated_calls: u32) -> Self {
        Self {
            max_iterations,
            max_repeated_calls: max_repeated_calls.max(1),
            iterations: 0,
            last_signature: None,
            repeated_calls: 0,
            control: TurnControl::new(),
        }
    }

    /// 取共享信号，交给 UI 线程去中断 / 插话。
    #[must_use]
    pub fn control(&self) -> &TurnControl {
        &self.control
    }

    /// 已完成迭代数。
    #[must_use]
    pub const fn iterations(&self) -> u32 {
        self.iterations
    }

    /// 是否还有剩余迭代预算。
    #[must_use]
    pub const fn has_iterations_left(&self) -> bool {
        self.iterations < self.max_iterations
    }

    /// 开始下一轮。超过上限返回 [`LoopViolation::MaxIterations`]，
    /// 且不会把计数继续往上加（便于重复调用时错误信息保持一致）。
    pub fn begin_iteration(&mut self) -> Result<u32, LoopViolation> {
        self.check_interrupt()?;
        if self.iterations >= self.max_iterations {
            return Err(LoopViolation::MaxIterations { limit: self.max_iterations });
        }
        self.iterations = self.iterations.saturating_add(1);
        Ok(self.iterations)
    }

    /// 记录一次工具调用并做重复检测。
    ///
    /// 只有**连续**相同才算重复：`A A B A` 中第二次 A 不构成重复，
    /// 因为中间换了调用，说明模型在推进而不是卡死。
    pub fn record_call(&mut self, tool: &str, args_signature: &str) -> Result<u32, LoopViolation> {
        let signature = format!("{tool}{SIGNATURE_SEPARATOR}{args_signature}");
        if self.last_signature.as_deref() == Some(signature.as_str()) {
            self.repeated_calls = self.repeated_calls.saturating_add(1);
        } else {
            self.last_signature = Some(signature);
            self.repeated_calls = 1;
        }

        if self.repeated_calls >= self.max_repeated_calls {
            return Err(LoopViolation::RepeatedCall {
                tool: tool.to_string(),
                repeats: self.repeated_calls,
            });
        }
        Ok(self.repeated_calls)
    }

    /// 手动重置重复计数（例如人批准了一次“确实要重试”的操作）。
    pub fn reset_repeated_calls(&mut self) {
        self.last_signature = None;
        self.repeated_calls = 0;
    }

    /// 若已中断则返回 [`LoopViolation::Interrupted`]，供每步开头的早退检查。
    pub fn check_interrupt(&self) -> Result<(), LoopViolation> {
        if self.control.is_interrupted() {
            return Err(LoopViolation::Interrupted);
        }
        Ok(())
    }

    /// 迭代边界的统一判定，等价于 `self.control().next_decision()`。
    pub fn next_decision(&self) -> TurnDecision {
        self.control.next_decision()
    }
}

/// 计算一次工具调用的稳定签名。
///
/// 参数先做规范化（键排序、去掉 null 之类的无意义差异），再哈希；
/// 这样“同样的意图、不同的 JSON 键顺序”不会被误判成两次不同调用。
#[must_use]
pub fn call_signature(tool: &str, args: &Map<String, Value>) -> String {
    let canonical = Value::Object(canonical_args(args));
    // `to_string` 对已构造的 Value 不会失败；失败时退回空对象字符串，
    // 效果是“无法区分参数”，只会更保守地触发重复检测。
    let serialized = serde_json::to_string(&canonical).unwrap_or_else(|_| "{}".to_string());
    sha256_hex(format!("{tool}{SIGNATURE_SEPARATOR}{serialized}").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    #[test]
    fn iteration_limit_is_inclusive_and_does_not_overrun() {
        let mut guard = LoopGuard::new(2, 3);
        assert_eq!(guard.begin_iteration(), Ok(1));
        assert_eq!(guard.begin_iteration(), Ok(2));
        assert_eq!(guard.begin_iteration(), Err(LoopViolation::MaxIterations { limit: 2 }));
        assert_eq!(guard.iterations(), 2);
        assert!(!guard.has_iterations_left());
    }

    #[test]
    fn zero_iteration_limit_refuses_to_start() {
        let mut guard = LoopGuard::new(0, 3);
        assert_eq!(guard.begin_iteration(), Err(LoopViolation::MaxIterations { limit: 0 }));
    }

    #[test]
    fn repeated_identical_calls_are_detected() {
        let mut guard = LoopGuard::new(10, 3);
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(1));
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(2));
        assert_eq!(
            guard.record_call("agent.exec", "h1"),
            Err(LoopViolation::RepeatedCall { tool: "agent.exec".to_string(), repeats: 3 })
        );
    }

    #[test]
    fn different_arguments_reset_the_repeat_counter() {
        let mut guard = LoopGuard::new(10, 2);
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(1));
        assert_eq!(guard.record_call("agent.exec", "h2"), Ok(1));
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(1));
    }

    #[test]
    fn different_tool_with_same_args_is_not_repeated() {
        let mut guard = LoopGuard::new(10, 2);
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(1));
        assert_eq!(guard.record_call("agent.list", "h1"), Ok(1));
    }

    #[test]
    fn reset_repeated_calls_clears_the_counter() {
        let mut guard = LoopGuard::new(10, 2);
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(1));
        guard.reset_repeated_calls();
        assert_eq!(guard.record_call("agent.exec", "h1"), Ok(1));
    }

    #[test]
    fn interrupt_is_sticky_and_blocks_new_iterations() {
        let mut guard = LoopGuard::new(10, 3);
        guard.control().interrupt();
        assert!(guard.control().is_interrupted());
        assert_eq!(guard.check_interrupt(), Err(LoopViolation::Interrupted));
        assert_eq!(guard.begin_iteration(), Err(LoopViolation::Interrupted));
        assert_eq!(guard.iterations(), 0);
    }

    #[test]
    fn steering_queue_is_fifo_and_blocks_after_close() {
        let control = TurnControl::new();
        assert!(control.push_steering("先看日志"));
        assert!(control.push_steering("再看磁盘"));
        assert!(!control.push_steering("   "));
        assert_eq!(control.pending_steering(), 2);
        assert_eq!(control.take_steering().as_deref(), Some("先看日志"));
        assert_eq!(control.take_steering().as_deref(), Some("再看磁盘"));
        assert_eq!(control.take_steering(), None);

        control.close();
        assert!(!control.push_steering("太晚了"));
        assert_eq!(control.next_decision(), TurnDecision::Finish);
    }

    #[test]
    fn interrupted_turn_finishes_instead_of_consuming_steering() {
        let control = TurnControl::new();
        control.push_steering("这条不该被执行");
        control.interrupt();
        assert_eq!(control.next_decision(), TurnDecision::Finish);
        // 队列内容保留，便于事后审计人到底说过什么。
        assert_eq!(control.pending_steering(), 1);
    }

    #[test]
    fn next_decision_returns_steering_before_continue() {
        let control = TurnControl::new();
        assert_eq!(control.next_decision(), TurnDecision::Continue);
        control.push_steering("改成只读");
        assert_eq!(control.next_decision(), TurnDecision::Steer("改成只读".to_string()));
        assert_eq!(control.next_decision(), TurnDecision::Continue);
    }

    #[test]
    fn call_signature_ignores_key_order() {
        let first = args(json!({"b": 2, "a": 1}));
        let second = args(json!({"a": 1, "b": 2}));
        assert_eq!(call_signature("agent.exec", &first), call_signature("agent.exec", &second));
    }

    #[test]
    fn call_signature_differs_by_tool_and_value() {
        let arguments = args(json!({"command": "whoami"}));
        assert_ne!(
            call_signature("agent.exec", &arguments),
            call_signature("agent.list", &arguments)
        );
        let other = args(json!({"command": "ipconfig"}));
        assert_ne!(call_signature("agent.exec", &arguments), call_signature("agent.exec", &other));
    }

    #[test]
    fn violation_codes_are_stable() {
        assert_eq!(LoopViolation::Interrupted.code(), "INTERRUPTED");
        assert_eq!(LoopViolation::MaxIterations { limit: 1 }.code(), "LOOP_LIMIT");
        assert_eq!(
            LoopViolation::RepeatedCall { tool: "t".to_string(), repeats: 3 }.code(),
            "REPEATED_CALL"
        );
        assert!(!LoopViolation::Interrupted.retryable());
    }
}
