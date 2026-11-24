//! 真实键鼠驱动的单元测试：用记录型 `CoreDispatch` 截获事件批次，
//! 断言「计划步骤 → RDP wire 事件」的翻译结果、失败即停行为，
//! 以及 `expect` 有值时「先取基准、再发动作、再等变化」的探测顺序。

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::ai::types::ToolError;
use crate::remote::input::{RdpInputEvent, RdpMouseButton};

use super::super::super::runtime::{CoreCommand, CoreDispatch, DispatchFuture};
use super::super::plan::parse_plan;
use super::super::plan_run::{PlanReport, execute};
use super::RemoteInputDriver;

/// 用例统一用的会话号；非 1 是为了证明驱动确实透传了 `screen_plan` 的入参。
const SESSION_ID: u64 = 7;

/// 记录型核心：把收到的命令原样存下来，不碰数据库也不碰连接。
///
/// 画面判定的第 2 段（`reset:false`）按预设队列回 `changed`；队列耗尽后
/// 一律回 `false`，这样「始终不变」的用例不必显式铺满轮询次数。
struct RecordingCore {
    /// 按到达顺序保存的命令。
    seen: Mutex<Vec<CoreCommand>>,
    /// 逐次供给 `wait_change` 的 `changed` 取值。
    changes: Mutex<VecDeque<bool>>,
}

impl RecordingCore {
    /// 空脚本：所有变化探测都回 `changed:false`。
    fn new() -> Self {
        Self { seen: Mutex::new(Vec::new()), changes: Mutex::new(VecDeque::new()) }
    }

    /// 指定变化的出现顺序；排在前面的是更早的轮询回合。
    fn with_changes(changes: Vec<bool>) -> Self {
        Self { seen: Mutex::new(Vec::new()), changes: Mutex::new(changes.into()) }
    }

    fn seen(&self) -> Vec<CoreCommand> {
        self.seen.lock().expect("记录锁未中毒").clone()
    }
}

impl CoreDispatch for RecordingCore {
    fn dispatch<'a>(
        &'a self,
        command: CoreCommand,
    ) -> DispatchFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            let reply = match &command {
                // 等基准只看「能不能拿到帧」，不看变化位：基准本身就是当前帧。
                CoreCommand::RdpProbe { reset: true, .. } => json!({
                    "baselineSequence": 1,
                    "sequence": 1,
                    "changedRatio": 0.0,
                    "changed": false,
                }),
                // 等变化：按脚本出值，脚本耗尽后一律「没变」。
                CoreCommand::RdpProbe { reset: false, .. } => {
                    let changed =
                        self.changes.lock().expect("脚本锁未中毒").pop_front().unwrap_or(false);
                    json!({
                        "baselineSequence": 1,
                        "sequence": 2,
                        "changedRatio": if changed { 0.25 } else { 0.0 },
                        "changed": changed,
                    })
                }
                _ => json!({}),
            };
            self.seen.lock().expect("记录锁未中毒").push(command);
            Ok(reply)
        })
    }

    fn read_loot<'a>(&'a self, _loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// 跑一段计划，不预设画面变化；settle 与轮询间隔都置 0。
async fn run(steps: Value) -> (Vec<CoreCommand>, PlanReport) {
    drive(steps, RecordingCore::new()).await
}

/// 同上，但预设 `wait_change` 的逐轮回答。
async fn run_with(steps: Value, changes: Vec<bool>) -> (Vec<CoreCommand>, PlanReport) {
    drive(steps, RecordingCore::with_changes(changes)).await
}

/// 真正执行计划：把记录型核心借给驱动，跑完再取命令流水。
async fn drive(steps: Value, core: RecordingCore) -> (Vec<CoreCommand>, PlanReport) {
    let plan = parse_plan(&json!({ "steps": steps })).expect("计划应通过格式校验");
    let driver = RemoteInputDriver::new(&core, SESSION_ID).without_settle();
    let report = execute(&driver, &plan).await;
    (core.seen(), report)
}

/// 从命令流水里抽出键鼠事件，顺带核对会话号没有被改写；探测命令跳过。
fn sent_events(commands: &[CoreCommand]) -> Vec<RdpInputEvent> {
    let mut events = Vec::new();
    for command in commands {
        match command {
            CoreCommand::RdpInput { session_id, events: batch } => {
                assert_eq!(*session_id, SESSION_ID);
                events.extend(batch.iter().cloned());
            }
            CoreCommand::RdpProbe { .. } => {}
            other => panic!("只应收到 RdpInput 或 RdpProbe，收到 {other:?}"),
        }
    }
    events
}

/// 数一数画面探测发了几次，并按 `reset` 分开计数（基准 / 变化）。
fn probe_counts(commands: &[CoreCommand]) -> (usize, usize) {
    let mut baseline = 0;
    let mut change = 0;
    for command in commands {
        if let CoreCommand::RdpProbe { reset, .. } = command {
            if *reset {
                baseline += 1;
            } else {
                change += 1;
            }
        }
    }
    (baseline, change)
}

/// type：一步只发一条 `Text`，不逐字符拆扫描码；没有 expect 就不探测画面。
#[tokio::test]
async fn type_step_sends_single_text_event() {
    let (commands, report) = run(json!([{ "action": "type", "target": "whoami" }])).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });
    assert_eq!(sent_events(&commands), vec![RdpInputEvent::Text { text: "whoami".to_owned() }]);
    assert_eq!(probe_counts(&commands), (0, 0), "没有 expect 就不该有任何画面探测");
}

/// key Enter：先按下再抬起，两条事件顺序固定。
#[tokio::test]
async fn key_step_presses_then_releases() {
    let (commands, report) = run(json!([{ "action": "key", "target": "Enter" }])).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });
    assert_eq!(
        sent_events(&commands),
        vec![
            RdpInputEvent::Key { code: "Enter".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Enter".to_owned(), pressed: false },
        ]
    );
}

/// ctrl+esc：修饰键先下压，再逆序弹起，保证组合键语义正确。
#[tokio::test]
async fn chord_presses_modifiers_first_then_releases_reverse() {
    let (commands, report) = run(json!([{ "action": "key", "target": "ctrl+esc" }])).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });
    assert_eq!(
        sent_events(&commands),
        vec![
            RdpInputEvent::Key { code: "ControlLeft".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Escape".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Escape".to_owned(), pressed: false },
            RdpInputEvent::Key { code: "ControlLeft".to_owned(), pressed: false },
        ]
    );
}

/// CTRL+SHIFT+Esc：三个键的大小写都不敏感，六条事件三下三上。
#[tokio::test]
async fn chord_matching_is_case_insensitive() {
    let (commands, report) = run(json!([{ "action": "key", "target": "CTRL+SHIFT+Esc" }])).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });
    assert_eq!(
        sent_events(&commands),
        vec![
            RdpInputEvent::Key { code: "ControlLeft".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "ShiftLeft".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Escape".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Escape".to_owned(), pressed: false },
            RdpInputEvent::Key { code: "ShiftLeft".to_owned(), pressed: false },
            RdpInputEvent::Key { code: "ControlLeft".to_owned(), pressed: false },
        ]
    );
}

/// click：`x,y` 像素坐标 → 同坐标左键按下 + 抬起，先按后抬。
#[tokio::test]
async fn click_step_sends_left_button_down_then_up() {
    let (commands, report) = run(json!([{ "action": "click", "target": "100,200" }])).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });
    assert_eq!(
        sent_events(&commands),
        vec![
            RdpInputEvent::MouseButton {
                button: RdpMouseButton::Left,
                pressed: true,
                x: 100,
                y: 200,
            },
            RdpInputEvent::MouseButton {
                button: RdpMouseButton::Left,
                pressed: false,
                x: 100,
                y: 200,
            },
        ]
    );
}

/// 控件名不降级：解析阶段就报错，一条命令都不发。
#[tokio::test]
async fn click_by_control_name_fails_before_sending_anything() {
    let (commands, report) = run(json!([{ "action": "click", "target": "开始菜单" }])).await;
    assert!(commands.is_empty(), "失败必须发生在发事件之前");
    match report {
        PlanReport::Failed { completed: 0, failed_step: 1, reason, .. } => {
            assert!(reason.contains("x,y"), "错误应提示像素坐标：{reason}");
        }
        other => panic!("应是第一步失败，实际 {other:?}"),
    }
}

/// wait 不发命令，但算完成一步：它只承担步间等待。
#[tokio::test]
async fn wait_step_sends_nothing_and_counts_as_completed() {
    let (commands, report) = run(json!([{ "action": "wait" }])).await;
    assert!(commands.is_empty(), "wait 不应向核心发空命令");
    assert_eq!(report, PlanReport::Settled { completed: 1 });
}

/// 有 expect 且画面确实变化：先取基准、再发事件、再等变化，一步通过。
#[tokio::test]
async fn expect_changed_settles_once_probe_reports_change() {
    let steps = json!([{ "action": "type", "target": "dir", "expect": "changed" }]);
    let (commands, report) = run_with(steps, vec![true]).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });

    // 顺序铁律：基准帧必须早于键鼠事件，否则「变化」没有比较对象。
    let baseline_at = commands
        .iter()
        .position(|c| matches!(c, CoreCommand::RdpProbe { reset: true, .. }))
        .expect("应先取基准帧");
    let input_at = commands
        .iter()
        .position(|c| matches!(c, CoreCommand::RdpInput { .. }))
        .expect("应发出按键事件");
    assert!(baseline_at < input_at, "取基准必须发生在发事件之前");
    assert_eq!(sent_events(&commands), vec![RdpInputEvent::Text { text: "dir".to_owned() }]);
    assert_eq!(probe_counts(&commands), (1, 1), "一次基准 + 一次命中变化");
}

/// 画面始终不变：按 timeout 停下并说明「没有达到」，不谎报成功。
#[tokio::test]
async fn expect_changed_times_out_without_change() {
    let steps = json!([{ "action": "key", "target": "Enter", "expect": "changed", "timeout": 1 }]);
    let (commands, report) = run(steps).await;

    match report {
        PlanReport::Failed { completed: 0, failed_step: 1, reason, code } => {
            assert!(reason.contains("没有达到"), "失败原因要说清现象：{reason}");
            assert!(code.is_none(), "单纯的 expect 不满足不带稳定错误码");
        }
        other => panic!("应是第一步失败，实际 {other:?}"),
    }
    // 事件仍然发过：判定失败不等于动作没执行。
    assert_eq!(
        sent_events(&commands),
        vec![
            RdpInputEvent::Key { code: "Enter".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Enter".to_owned(), pressed: false },
        ]
    );
    let (baseline, change) = probe_counts(&commands);
    assert_eq!(baseline, 1);
    assert!(change > 1, "1 秒内应按轮询间隔探测多次，实际 {change} 次");
}

/// 不支持的 expect 文案：必须在发任何命令之前拒绝，不猜语义。
#[tokio::test]
async fn unsupported_expect_is_rejected_before_any_command() {
    let steps = json!([{ "action": "click", "target": "10,10", "expect": "菜单展开" }]);
    let (commands, report) = run(steps).await;
    assert!(commands.is_empty(), "解析失败不得先打键鼠事件到远端");
    match report {
        PlanReport::Failed { completed: 0, failed_step: 1, reason, code } => {
            assert_eq!(code.as_deref(), Some("INVALID_ARGS"));
            assert!(reason.contains("changed"), "错误要带可用写法：{reason}");
        }
        other => panic!("应是第一步失败，实际 {other:?}"),
    }
}

/// wait + 无 expect：零命令、零探测，只按 settle 计一步完成。
#[tokio::test]
async fn wait_without_expect_sends_nothing() {
    let (commands, report) = run(json!([{ "action": "wait", "timeout": 1 }])).await;
    assert!(commands.is_empty(), "无 expect 的 wait 不应触碰核心");
    assert_eq!(report, PlanReport::Settled { completed: 1 });
}
