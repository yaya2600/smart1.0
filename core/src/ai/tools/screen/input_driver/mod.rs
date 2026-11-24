//! `screen_plan` 的真实键鼠驱动：把计划的 click / type / key / wait 翻译成
//! RDP 输入事件，经 [`CoreCommand::RdpInput`] 一次性投给已打开的 RDP 会话。
//!
//! 为什么单独成文件：`plan_run.rs` 只定义执行器与驱动接口，这里只做
//! 「计划步骤 → 远端 wire 事件」的翻译与校验；两边各自守行数、各自测试。
//! `expect` 有值时做画面判定：先把当前帧记为基准，再发输入事件，然后轮询
//! [`CoreCommand::RdpProbe`] 直到整帧或指定区域出现变化；没有 `expect`
//! 时保持旧行为（发完事件按 settle 等待，零画面探测），不会假装「看」到了什么。

use std::time::{Duration, Instant};

use tracing::debug;

use crate::ai::types::ToolError;
use crate::remote::input::{RdpInputEvent, RdpMouseButton};

use super::super::runtime::{CoreCommand, CoreDispatch, DispatchFuture};
use super::expect;
use super::plan::{Step, StepAction};
use super::plan_run::{PlanDriver, StepOutcome};

mod probe;

/// 日志目标与其他 AI 运行期模块一致，便于按 `smartlink_ai` 过滤。
const LOG_TARGET: &str = "smartlink_ai";
/// 一步发出后固定等待的毫秒数。
///
/// 250 ms 是「给远端一点时间把结果画出来」的折中值：太短会让下一步点到旧画面，
/// 太长会让一段 20 步的流程多等好几秒。有 `expect` 时这只是轮询前的缓冲，
/// 真正的判定由 [`probe`] 按帧号轮询完成。
const STEP_SETTLE_MS: u64 = 250;
/// 画面判定的轮询间隔毫秒数。
///
/// 200 ms 与 RDP 帧到达节奏同量级：再密只是空转查重，再疏会让一步多等半秒以上。
const PROBE_POLL_MS: u64 = 200;
/// 组合键分隔符：`ctrl+shift+esc` 按它拆开。
const KEY_SEPARATOR: char = '+';
/// 坐标分隔符：`click` 的目标写成 `x,y`。
const POINT_SEPARATOR: char = ',';
/// ASCII 字母区间下界，用来把 `a` 归一成 `KeyA`。
const LETTER_LOWER_A: u8 = b'a';
/// ASCII 字母区间上界。
const LETTER_LOWER_Z: u8 = b'z';
/// 功能键 F 的序号上界，用来拼 `F1`..`F12`。
const FUNCTION_KEY_MAX: u8 = 12;
/// 单个字符的字节长度；只有这种长度才当字母 / 数字 / 符号处理。
const SINGLE_CHAR_LEN: usize = 1;

/// 已打开的 RDP 会话的键鼠驱动。
///
/// 持有 `dyn CoreDispatch` 而不是具体 `Core`：工具层只认命令通道，
/// 单测可以用记录型实现回放，不碰真实连接。
pub(super) struct RemoteInputDriver<'a> {
    /// 工具层到核心的命令通道。
    core: &'a dyn CoreDispatch,
    /// 目标远程会话号，来自 `screen_plan` 的 `sessionId`。
    session_id: u64,
    /// 每步发出后等待的毫秒数；测试里置 0，避免真的睡。
    settle_ms: u64,
    /// 画面判定的轮询间隔毫秒数；测试里置 0，轮询改走最小让步。
    probe_poll_ms: u64,
}

impl<'a> RemoteInputDriver<'a> {
    /// 生产入口：固定使用 [`STEP_SETTLE_MS`]。
    pub(super) fn new(core: &'a dyn CoreDispatch, session_id: u64) -> Self {
        Self { core, session_id, settle_ms: STEP_SETTLE_MS, probe_poll_ms: PROBE_POLL_MS }
    }

    /// 测试用构造：把 settle 与轮询间隔都置 0，用例不必等真实时间。
    #[cfg(test)]
    fn without_settle(mut self) -> Self {
        self.settle_ms = 0;
        self.probe_poll_ms = 0;
        self
    }
}

impl PlanDriver for RemoteInputDriver<'_> {
    fn perform<'a>(&'a self, step: &'a Step) -> DispatchFuture<'a, Result<StepOutcome, ToolError>> {
        Box::pin(async move {
            // expect 先解析：不支持的写法必须在发任何命令之前失败，否则会先把
            // 键鼠事件打到远端，再回头说「我不知道怎么判定」。
            let expect = match step.expect.as_deref() {
                Some(raw) => Some(expect::parse(raw)?),
                None => None,
            };
            let events = build_events(step)?;
            let Some(expect) = expect else {
                // 没有 expect：保持旧行为，零画面探测。
                self.send_events(step, &events).await?;
                self.settle().await;
                return Ok(StepOutcome { satisfied: true, detail: None });
            };

            // 超时预算覆盖本步的「等基准 + 发动作 + 等变化」全过程。
            let deadline = Instant::now() + Duration::from_secs(step.timeout_secs);
            let rect = expect.rect();
            let baseline_ready = probe::wait_baseline(
                self.core,
                self.session_id,
                rect,
                deadline,
                self.probe_poll_ms,
            )
            .await?;
            if !baseline_ready {
                return Ok(StepOutcome {
                    satisfied: false,
                    detail: Some(format!("{} 秒内没有收到可作基准的画面", step.timeout_secs)),
                });
            }

            self.send_events(step, &events).await?;
            self.settle().await;

            let changed =
                probe::wait_change(self.core, self.session_id, rect, deadline, self.probe_poll_ms)
                    .await?;
            if changed {
                return Ok(StepOutcome { satisfied: true, detail: None });
            }
            Ok(StepOutcome {
                satisfied: false,
                detail: Some(format!(
                    "画面在 {} 秒内没有达到 expect 描述的变化（{}）",
                    step.timeout_secs,
                    expect.describe()
                )),
            })
        })
    }
}

impl RemoteInputDriver<'_> {
    /// 发一批输入事件；空批次（wait 步）不向核心发空命令。
    async fn send_events(&self, step: &Step, events: &[RdpInputEvent]) -> Result<(), ToolError> {
        if events.is_empty() {
            return Ok(());
        }
        let sent = events.len();
        self.core
            .dispatch(CoreCommand::RdpInput {
                session_id: self.session_id,
                events: events.to_vec(),
            })
            .await?;
        debug!(
            target: LOG_TARGET,
            session_id = self.session_id,
            action = step.action.as_str(),
            sent,
            "计划步骤已提交键鼠事件"
        );
        Ok(())
    }

    /// 动作发出后的固定缓冲；有 expect 时立刻进入轮询也算一种缓冲。
    async fn settle(&self) {
        if self.settle_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.settle_ms)).await;
        }
    }
}

/// 把一步翻译成事件批次；任何不认识的键名 / 坐标格式都在发事件前报错。
fn build_events(step: &Step) -> Result<Vec<RdpInputEvent>, ToolError> {
    match step.action {
        StepAction::Click => {
            let (x, y) = parse_point(&step.target)?;
            // 一次点击 = 同坐标的按下 + 抬起；wire 层要求先 move 再按键，
            // `MouseButton` 自带坐标，编码时会先发 move。
            Ok(vec![
                RdpInputEvent::MouseButton { button: RdpMouseButton::Left, pressed: true, x, y },
                RdpInputEvent::MouseButton { button: RdpMouseButton::Left, pressed: false, x, y },
            ])
        }
        StepAction::Type => Ok(vec![RdpInputEvent::Text { text: step.target.clone() }]),
        StepAction::Key => {
            let codes = parse_chord(&step.target)?;
            let mut events = Vec::with_capacity(codes.len().saturating_mul(2));
            // 修饰键必须先按下、最后抬起：按顺序下压，再逆序弹起。
            for code in &codes {
                events.push(RdpInputEvent::Key { code: code.clone(), pressed: true });
            }
            for code in codes.iter().rev() {
                events.push(RdpInputEvent::Key { code: code.clone(), pressed: false });
            }
            Ok(events)
        }
        StepAction::Wait => Ok(Vec::new()),
    }
}

/// 解析 `x,y` 像素坐标；本轮不支持按控件名点击，收到非坐标就明确报错。
fn parse_point(raw: &str) -> Result<(u16, u16), ToolError> {
    let (raw_x, raw_y) = raw.split_once(POINT_SEPARATOR).ok_or_else(|| {
        ToolError::invalid(format!(
            "click 目标必须是 `x,y` 像素坐标，收到 `{raw}`；本轮不支持按控件名点击"
        ))
    })?;
    Ok((parse_coord(raw_x, raw)?, parse_coord(raw_y, raw)?))
}

/// 单个坐标分量必须是 0..=65535 的整数。
fn parse_coord(raw: &str, whole: &str) -> Result<u16, ToolError> {
    let text = raw.trim();
    text.parse::<u16>().map_err(|_| {
        ToolError::invalid(format!("坐标 `{whole}` 无效：`{text}` 必须是 0..=65535 的整数"))
    })
}

/// 解析组合键：按 `+` 拆开，每段归一成 DOM `KeyboardEvent.code`。
fn parse_chord(raw: &str) -> Result<Vec<String>, ToolError> {
    let mut codes = Vec::new();
    for token in raw.split(KEY_SEPARATOR) {
        if token.trim().is_empty() {
            return Err(ToolError::invalid(format!(
                "组合键 `{raw}` 含空段；键名之间用一个 `+` 连接，例如 ctrl+shift+esc"
            )));
        }
        codes.push(canonical_key(token)?);
    }
    Ok(codes)
}

/// 把口语键名归一成 DOM code：`enter` → `Enter`、`a` → `KeyA`、`ctrl` → `ControlLeft`。
///
/// 白名单之外一律拒绝，不猜键位：发错键比报错更难排查。
fn canonical_key(raw: &str) -> Result<String, ToolError> {
    let token = raw.trim();
    if token.is_empty() {
        return Err(ToolError::invalid("键名不能为空"));
    }
    let lower = token.to_ascii_lowercase();
    if let Some(code) = named_key(&lower) {
        return Ok(code.to_owned());
    }
    if let Some(code) = single_key(token) {
        return Ok(code);
    }
    if let Some(code) = function_key(&lower) {
        return Ok(code);
    }
    if DOM_CODES.split(',').any(|code| code == token) {
        return Ok(token.to_owned());
    }
    Err(ToolError::invalid(format!("不支持的键名 `{token}`；{KEY_HELP}")))
}

/// 具名键与单字母 / 数字 / 符号的别名表。
fn named_key(lower: &str) -> Option<&'static str> {
    let code = match lower {
        "enter" | "return" => "Enter",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" | "spacebar" => "Space",
        "backspace" => "Backspace",
        "del" | "delete" => "Delete",
        "ins" | "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" => "PageDown",
        "up" | "arrowup" => "ArrowUp",
        "down" | "arrowdown" => "ArrowDown",
        "left" | "arrowleft" => "ArrowLeft",
        "right" | "arrowright" => "ArrowRight",
        "ctrl" | "control" => "ControlLeft",
        "shift" => "ShiftLeft",
        "alt" => "AltLeft",
        "win" | "meta" | "super" => "MetaLeft",
        "capslock" | "caps" => "CapsLock",
        "numlock" => "NumLock",
        ";" => "Semicolon",
        "=" => "Equal",
        "," => "Comma",
        "-" => "Minus",
        "." => "Period",
        "/" => "Slash",
        "`" => "Backquote",
        "[" => "BracketLeft",
        "]" => "BracketRight",
        "\\" => "Backslash",
        "'" => "Quote",
        _ => return None,
    };
    Some(code)
}

/// 单字母 / 单数字：`a` → `KeyA`，`0` → `Digit0`。
fn single_key(token: &str) -> Option<String> {
    if token.len() != SINGLE_CHAR_LEN {
        return None;
    }
    let byte = token.as_bytes()[0];
    if (LETTER_LOWER_A..=LETTER_LOWER_Z).contains(&byte) {
        return Some(format!("Key{}", (byte as char).to_ascii_uppercase()));
    }
    if byte.is_ascii_uppercase() {
        return Some(format!("Key{}", byte as char));
    }
    if byte.is_ascii_digit() {
        return Some(format!("Digit{}", byte as char));
    }
    None
}

/// 功能键：`f1`..`f12`（大小写不敏感）→ `F1`..`F12`。
fn function_key(lower: &str) -> Option<String> {
    let digits = lower.strip_prefix('f')?;
    let number = digits.parse::<u8>().ok()?;
    (1..=FUNCTION_KEY_MAX).contains(&number).then(|| format!("F{number}"))
}

/// `RdpInputEvent::Key` 认的 DOM 键名白名单；扫描码仍只由 `remote::input` 持有。
///
/// 只用于识别「已经是 DOM code」的入参，不含扫描码本身——扫描码仍在
/// `remote::input` 独占，避免两份真源。写成逗号串是为了不再占 50 多行数组。
const DOM_CODES: &str = "Escape,Backspace,Tab,Enter,Space,ShiftLeft,ShiftRight,ControlLeft,ControlRight,AltLeft,AltRight,MetaLeft,MetaRight,ArrowUp,ArrowDown,ArrowLeft,ArrowRight,Home,End,PageUp,PageDown,Insert,Delete,Backquote,Minus,Equal,BracketLeft,BracketRight,Backslash,Semicolon,Quote,Comma,Period,Slash,CapsLock,NumLock,Numpad0,Numpad1,Numpad2,Numpad3,Numpad4,Numpad5,Numpad6,Numpad7,Numpad8,Numpad9,NumpadMultiply,NumpadAdd,NumpadSubtract,NumpadDecimal,NumpadEnter,NumpadDivide";

/// 键名报错时给模型的速查表。
const KEY_HELP: &str = "可用 Enter / Esc / Tab / Space / Backspace / Delete / Insert / Home / End / PageUp / PageDown / 方向键 / ctrl / shift / alt / win / a-z / 0-9 / f1-f12 / 常见符号，或 DOM `KeyboardEvent.code`（如 KeyA、ControlLeft）";

#[cfg(test)]
mod tests;
