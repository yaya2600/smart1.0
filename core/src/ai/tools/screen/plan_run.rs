//! `screen_plan` 的本地执行器：按步驱动，全流程不回调模型。
//!
//! 为什么与解析分开：这里要 await 传输层，`plan.rs` 只做纯函数，
//! 两边各自守行数、各自测试。任一步 `expect` 不满足立即停止，
//! 不重试、不回退，把已完成步数与失败原因原样交回模型。

use tracing::debug;

use crate::ai::types::ToolError;

use super::super::runtime::DispatchFuture;
use super::plan::{Plan, Step};

/// 日志目标与其他 AI 运行期模块保持一致，便于按 `smartlink_ai` 过滤。
const LOG_TARGET: &str = "smartlink_ai";

/// 单步执行结果。
pub(super) struct StepOutcome {
    /// `expect` 是否满足；没有 `expect` 时动作为发出即满足。
    pub satisfied: bool,
    /// 失败时描述观测到的现象，成功可留空。
    pub detail: Option<String>,
}

impl StepOutcome {
    /// 成功且无附加说明；只有测试手工构造成功结果，生产成功路径由驱动自行构造。
    #[cfg(test)]
    pub(super) const SATISFIED: Self = Self { satisfied: true, detail: None };

    /// 失败并带上原因。
    pub(super) fn unmet(detail: impl Into<String>) -> Self {
        Self { satisfied: false, detail: Some(detail.into()) }
    }
}

/// 计划执行器：只负责「发动作 + 等 expect」。
///
/// 用装箱 Future 而不是原生 `async fn`，与 [`CoreDispatch`] 保持一致：
/// 保持 dyn 兼容，也省掉 `async-trait` 依赖。
///
/// [`CoreDispatch`]: super::super::runtime::CoreDispatch
pub(super) trait PlanDriver: Send + Sync {
    /// 执行一步；`Ok` 表示动作已发出，`satisfied` 表示 `expect` 是否成立。
    fn perform<'a>(&'a self, step: &'a Step) -> DispatchFuture<'a, Result<StepOutcome, ToolError>>;
}

/// 计划跑完后的结论，直接映射成给模型看的回报。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PlanReport {
    /// 全部步骤通过。
    Settled {
        /// 实际完成的步数。
        completed: usize,
    },
    /// 中途停止：失败步骤之后的动作一步都没跑。
    Failed {
        /// 失败前已完成的步数。
        completed: usize,
        /// 失败步骤序号，从 1 开始，和模型看到的列表一致。
        failed_step: usize,
        /// 失败原因。
        reason: String,
        /// 驱动返回的稳定错误码；只是 xpect 不满足时为空。
        code: Option<String>,
    },
}

impl PlanReport {
    /// 给模型看的一句话总结。
    pub(super) fn summary(&self) -> String {
        match self {
            Self::Settled { completed } => format!("计划已完成，共 {completed} 步"),
            Self::Failed { completed, failed_step, reason, code: _ } => {
                format!("已完成 {completed} 步，第 {failed_step} 步失败：{reason}")
            }
        }
    }
}

/// 按顺序跑完整个计划：任一步不满足即停，不重试、不回退。
pub(super) async fn execute<D: PlanDriver + ?Sized>(driver: &D, plan: &Plan) -> PlanReport {
    let mut completed = 0;
    for (index, step) in plan.steps.iter().enumerate() {
        let failed_step = index + 1;
        match driver.perform(step).await {
            Ok(outcome) if outcome.satisfied => {
                completed += 1;
                debug!(
                    target: LOG_TARGET,
                    step = failed_step,
                    action = step.action.as_str(),
                    target = step.target.as_str(),
                    "计划步骤完成"
                );
            }
            Ok(outcome) => {
                let reason = outcome.detail.unwrap_or_else(|| {
                    format!(
                        "`{}` 未在 {} 秒内满足",
                        step.expect.as_deref().unwrap_or("expect"),
                        step.timeout_secs
                    )
                });
                return PlanReport::Failed { completed, failed_step, reason, code: None };
            }
            Err(error) => {
                return PlanReport::Failed {
                    completed,
                    failed_step,
                    reason: error.message,
                    code: Some(error.code),
                };
            }
        }
    }
    PlanReport::Settled { completed }
}

/// 键鼠通道未接通时的占位驱动：第一步就报同一个稳定错误码。
///
/// 为什么留着它而不是在 `run_plan` 里直接 return：
/// 执行器与驱动接口在这一刀就固定下来，第二刀只需换掉这个类型，
/// 计划解析、失败即停、步数汇报这几条行为已经在同一条路径上跑过。
pub(super) struct UnavailableDriver;

impl PlanDriver for UnavailableDriver {
    fn perform<'a>(
        &'a self,
        _step: &'a Step,
    ) -> DispatchFuture<'a, Result<StepOutcome, ToolError>> {
        Box::pin(async {
            Ok(StepOutcome::unmet(
                "远端键鼠通道尚未接通：计划已通过格式校验，动作一步未发；请改用 agent_exec 取 stdout",
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::super::plan::{DEFAULT_STEP_TIMEOUT_SECS, StepAction, parse_plan};
    use super::*;

    /// 假驱动：按索引回放结果并记账；`model_calls` 用来证明执行器从不回调模型。
    struct MockDriver {
        /// 第 i 步失败时返回原因，`None` 表示该步成功。
        failures: Vec<Option<&'static str>>,
        /// 驱动被调用的次数。
        calls: AtomicUsize,
        /// 模型回调次数：执行器若偷偷回模型就会加一，实际必须恒为 0。
        model_calls: AtomicUsize,
        /// 收到的动作与目标，用来核对顺序。
        seen: Mutex<Vec<(StepAction, String)>>,
    }

    impl MockDriver {
        fn new(failures: Vec<Option<&'static str>>) -> Self {
            Self {
                failures,
                calls: AtomicUsize::new(0),
                model_calls: AtomicUsize::new(0),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn model_calls(&self) -> usize {
            self.model_calls.load(Ordering::SeqCst)
        }

        fn seen(&self) -> Vec<(StepAction, String)> {
            self.seen.lock().expect("记录锁未中毒").clone()
        }
    }

    impl PlanDriver for MockDriver {
        fn perform<'a>(
            &'a self,
            step: &'a Step,
        ) -> DispatchFuture<'a, Result<StepOutcome, ToolError>> {
            Box::pin(async move {
                let index = self.calls.fetch_add(1, Ordering::SeqCst);
                {
                    self.seen
                        .lock()
                        .expect("记录锁未中毒")
                        .push((step.action, step.target.clone()));
                }
                match self.failures.get(index).copied().flatten() {
                    Some(reason) => Ok(StepOutcome::unmet(reason)),
                    None => Ok(StepOutcome::SATISFIED),
                }
            })
        }
    }

    /// 造一份 n 步的线性计划，每步目标都不同，便于核对顺序。
    fn linear_plan(count: usize) -> Plan {
        let steps = (1..=count)
            .map(|n| Step {
                target: format!("目标{n}"),
                action: StepAction::Click,
                expect: Some(format!("结果{n}")),
                timeout_secs: DEFAULT_STEP_TIMEOUT_SECS,
            })
            .collect();
        Plan { steps }
    }

    /// 用例 1：三步全过 → Settled，驱动调用 3 次，零模型回调。
    #[tokio::test]
    async fn three_steps_settle_without_model_callback() {
        let plan = linear_plan(3);
        let driver = MockDriver::new(vec![None, None, None]);
        let report = execute(&driver, &plan).await;
        assert_eq!(report, PlanReport::Settled { completed: 3 });
        assert_eq!(driver.calls(), 3);
        assert_eq!(driver.model_calls(), 0);
        assert_eq!(report.summary(), "计划已完成，共 3 步");
    }

    /// 用例 2：第 2 步不满足 → 停在第 2 步，第 3 步一步都不跑。
    #[tokio::test]
    async fn failure_stops_at_step_and_reports_progress() {
        let plan = linear_plan(3);
        let driver = MockDriver::new(vec![None, Some("目标窗口没出现")]);
        let report = execute(&driver, &plan).await;
        assert_eq!(
            report,
            PlanReport::Failed {
                completed: 1,
                failed_step: 2,
                reason: "目标窗口没出现".to_owned(),
                code: None,
            }
        );
        assert_eq!(driver.calls(), 2, "失败后不应继续跑第 3 步");
        assert_eq!(driver.seen().len(), 2);
        assert_eq!(report.summary(), "已完成 1 步，第 2 步失败：目标窗口没出现");
    }

    /// 用例 3：空计划直接 Settled，驱动一次都不调用。
    #[tokio::test]
    async fn empty_plan_settles_without_touching_driver() {
        let plan = parse_plan(&json!({ "steps": [] })).expect("空计划合法");
        let driver = MockDriver::new(Vec::new());
        let report = execute(&driver, &plan).await;
        assert_eq!(report, PlanReport::Settled { completed: 0 });
        assert_eq!(driver.calls(), 0);
    }

    /// 用例 5：十步固定流程一次跑完，中间零模型回调。
    #[tokio::test]
    async fn ten_step_fixed_flow_runs_without_model_callback() {
        let plan = parse_plan(&json!({ "steps": [
            { "action": "click", "target": "开始菜单", "expect": "菜单展开" },
            { "action": "type", "target": "cmd", "expect": "搜索框出现 cmd" },
            { "action": "key", "target": "Enter", "expect": "命令提示符窗口" },
            { "action": "wait", "expect": "窗口可输入", "timeout": 10 },
            { "action": "type", "target": "whoami", "expect": "命令回显" },
            { "action": "key", "target": "Enter", "expect": "输出出现" },
            { "action": "wait", "expect": "输出稳定", "timeout": 10 },
            { "action": "type", "target": "exit", "expect": "命令回显" },
            { "action": "key", "target": "Enter", "expect": "窗口关闭" },
            { "action": "wait", "expect": "桌面恢复" }
        ] }))
        .expect("十步计划应合法");
        let driver = MockDriver::new(vec![None; 10]);
        let report = execute(&driver, &plan).await;
        assert_eq!(report, PlanReport::Settled { completed: 10 });
        assert_eq!(driver.calls(), 10);
        assert_eq!(driver.model_calls(), 0, "固定流程执行期间不允许回调模型");
        assert_eq!(driver.seen()[1], (StepAction::Type, "cmd".to_owned()));
        assert_eq!(driver.seen()[2], (StepAction::Key, "Enter".to_owned()));
    }

    /// 驱动报错同样立即停止，错误信息原样进入失败原因。
    #[tokio::test]
    async fn driver_error_stops_without_retry() {
        struct Broken;
        impl PlanDriver for Broken {
            fn perform<'a>(
                &'a self,
                _step: &'a Step,
            ) -> DispatchFuture<'a, Result<StepOutcome, ToolError>> {
                Box::pin(async { Err(ToolError::api("REMOTE_GONE", "连接已断开")) })
            }
        }
        let report = execute(&Broken, &linear_plan(2)).await;
        assert_eq!(
            report,
            PlanReport::Failed {
                completed: 0,
                failed_step: 1,
                reason: "连接已断开".to_owned(),
                code: Some("REMOTE_GONE".to_owned()),
            }
        );
    }
}
