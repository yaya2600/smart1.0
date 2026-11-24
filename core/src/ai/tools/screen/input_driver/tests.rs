//! 真实键鼠驱动的单元测试：用记录型 `CoreDispatch` 截获事件批次，
//! 断言「计划步骤 → RDP wire 事件」的翻译结果与失败即停行为。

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
struct RecordingCore {
    /// 按到达顺序保存的命令。
    seen: Mutex<Vec<CoreCommand>>,
}

impl RecordingCore {
    fn new() -> Self {
        Self { seen: Mutex::new(Vec::new()) }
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
            self.seen.lock().expect("记录锁未中毒").push(command);
            Ok(json!({}))
        })
    }

    fn read_loot<'a>(&'a self, _loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// 跑一段计划，返回命令流水与执行报告；settle 置 0，用例不睡真实时间。
async fn run(steps: Value) -> (Vec<CoreCommand>, PlanReport) {
    let plan = parse_plan(&json!({ "steps": steps })).expect("计划应通过格式校验");
    let core = RecordingCore::new();
    let driver = RemoteInputDriver::new(&core, SESSION_ID).without_settle();
    let report = execute(&driver, &plan).await;
    (core.seen(), report)
}

/// 从命令流水里抽出键鼠事件，顺带核对会话号没有被改写。
fn sent_events(commands: &[CoreCommand]) -> Vec<RdpInputEvent> {
    let mut events = Vec::new();
    for command in commands {
        match command {
            CoreCommand::RdpInput { session_id, events: batch } => {
                assert_eq!(*session_id, SESSION_ID);
                events.extend(batch.iter().cloned());
            }
            other => panic!("只应收到 RdpInput，收到 {other:?}"),
        }
    }
    events
}

/// type：一步只发一条 `Text`，不逐字符拆扫描码。
#[tokio::test]
async fn type_step_sends_single_text_event() {
    let (commands, report) = run(json!([{ "action": "type", "target": "whoami" }])).await;
    assert_eq!(report, PlanReport::Settled { completed: 1 });
    assert_eq!(sent_events(&commands), vec![RdpInputEvent::Text { text: "whoami".to_owned() }]);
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
