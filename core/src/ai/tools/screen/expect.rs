//! `screen_plan` 的 `expect` 观察条件解析。
//!
//! 只认两种写法，不猜语义：
//! - `changed`：整帧画面相对本步开始时有变化；
//! - `diff:x,y,w,h`：指定矩形内有变化（像素坐标，宽高必须大于 0）。
//!
//! 为什么不做自然语言猜测：模型写「菜单展开」这类文案时，本工具没有 OCR /
//! 目标检测能力，假装满足比报错更危险。遇到不认识的 expect 一律在发任何
//! 输入事件之前拒绝，让模型改成可判定的写法。

use crate::ai::types::ToolError;

/// 一个可判定的观察条件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Expect {
    /// 整帧任意位置发生变化。
    Changed,
    /// 指定矩形内发生变化。
    Diff {
        /// 矩形左上角横坐标，像素。
        x: u16,
        /// 矩形左上角纵坐标，像素。
        y: u16,
        /// 矩形宽度，像素，必须大于 0。
        width: u16,
        /// 矩形高度，像素，必须大于 0。
        height: u16,
    },
}

impl Expect {
    /// 交给画面判定的矩形；`None` 表示整帧。
    pub(super) fn rect(&self) -> Option<(u16, u16, u16, u16)> {
        match *self {
            Self::Changed => None,
            Self::Diff { x, y, width, height } => Some((x, y, width, height)),
        }
    }

    /// 超时回报里给模型看的描述，避免只说「没满足」。
    pub(super) fn describe(&self) -> String {
        match *self {
            Self::Changed => "整帧画面发生变化".to_owned(),
            Self::Diff { x, y, width, height } => {
                format!("区域 ({x},{y}) {width}x{height} 内发生变化")
            }
        }
    }
}

/// 解析一步的 `expect` 文本。
///
/// 首尾空白会先去掉；除此之外不做任何模糊匹配——写错就报错。
pub(super) fn parse(raw: &str) -> Result<Expect, ToolError> {
    let text = raw.trim();
    let lower = text.to_ascii_lowercase();
    if lower == "changed" {
        return Ok(Expect::Changed);
    }
    if let Some(rest) = lower.strip_prefix("diff:") {
        return parse_rect(text, rest);
    }
    Err(unsupported(raw))
}

/// 解析 `x,y,w,h` 四段；缺段、负数、非数字、零宽高全部拒绝。
fn parse_rect(original: &str, body: &str) -> Result<Expect, ToolError> {
    let parts: Vec<&str> = body.split(',').map(str::trim).collect();
    if parts.len() != EXPECT_RECT_PARTS {
        return Err(ToolError::invalid(format!(
            "`expect` 的 `diff` 需要 x,y,width,height 四段，收到 `{original}`；{EXPECT_HELP}"
        )));
    }
    let x = parse_component(parts[0], original, "x")?;
    let y = parse_component(parts[1], original, "y")?;
    let width = parse_component(parts[2], original, "width")?;
    let height = parse_component(parts[3], original, "height")?;
    if width == 0 || height == 0 {
        return Err(ToolError::invalid(format!(
            "`expect` 的区域宽高必须大于 0，收到 `{original}`；{EXPECT_HELP}"
        )));
    }
    Ok(Expect::Diff { x, y, width, height })
}

/// 单个矩形分量必须是 0..=65535 的整数。
fn parse_component(raw: &str, whole: &str, name: &str) -> Result<u16, ToolError> {
    raw.parse::<u16>().map_err(|_| {
        ToolError::invalid(format!(
            "`expect` 的 `{name}` 必须是 0..=65535 的整数，收到 `{whole}`；{EXPECT_HELP}"
        ))
    })
}

/// 不支持的写法统一用这条错误，附带可用写法。
fn unsupported(raw: &str) -> ToolError {
    ToolError::invalid(format!("本轮不支持该 expect：`{raw}`；{EXPECT_HELP}"))
}

/// `diff` 必须正好四段。
const EXPECT_RECT_PARTS: usize = 4;
/// 报错时给模型的速查说明。
const EXPECT_HELP: &str =
    "本工具只支持 `changed`（整帧变化）或 `diff:x,y,width,height`（区域变化），不做文字 / 控件识别";

/// 解析与几何换算的单测：合法两型、越界、缺段、非数字、未知文案。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_changed() {
        assert_eq!(parse("changed").expect("整帧变化"), Expect::Changed);
        assert_eq!(parse("  CHANGED  ").expect("大小写与空白不敏感"), Expect::Changed);
        assert_eq!(parse("changed").expect("整帧").rect(), None);
    }

    #[test]
    fn parses_diff_rect() {
        let parsed = parse("diff:1,2,30,40").expect("合法区域");
        assert_eq!(parsed, Expect::Diff { x: 1, y: 2, width: 30, height: 40 });
        assert_eq!(parsed.rect(), Some((1, 2, 30, 40)));
        assert!(parsed.describe().contains("30x40"));
        assert_eq!(parse("DIFF:0,0,1,1").expect("前缀大小写不敏感").rect(), Some((0, 0, 1, 1)));
    }

    #[test]
    fn rejects_unknown_text_without_guessing() {
        for bad in ["菜单展开", "text:hello", "changed now", ""] {
            let error = parse(bad).expect_err("未知写法必须拒绝");
            assert_eq!(error.code, "INVALID_ARGS");
            assert!(error.message.contains("changed"), "错误要带可用写法：{}", error.message);
        }
    }

    #[test]
    fn rejects_bad_rect() {
        for bad in [
            "diff:1,2,3",       // 缺段
            "diff:1,2,3,4,5",   // 多段
            "diff:-1,0,3,4",    // 负数
            "diff:1,2,0,4",     // 零宽
            "diff:1,2,3,0",     // 零高
            "diff:1,2,3.5,4",   // 非整数
            "diff:70000,0,3,4", // 超 u16
            "diff:1,2,abc,4",   // 非数字
        ] {
            assert!(parse(bad).is_err(), "应拒绝 {bad}");
        }
    }
}
