//! 审批规则：解析“工具名 + 参数匹配器”形式的规则，并按固定顺序判定。
//!
//! 借鉴 claw-code 的 `rust/crates/runtime/src/permissions.rs`
//! （`PermissionRule` / `find_matching_rule` / `authorize_with_context`）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 为什么需要这一层：`policy.rs` 只回答“这个工具是只读还是写”，
//! 回答不了“同是 `agent_exec`，`whoami` 和 `rm -rf /` 该不该一个待遇”。
//! 规则表让操作者能写成：
//!
//! ```text
//! deny  agent_exec(rm -rf:*)
//! ask   agent_exec(*)
//! allow agent_list(*)
//! ```
//!
//! 判定顺序是固定且逐个注释的（见 [`RuleSet::evaluate`]），不依赖配置书写顺序。
//! 其中唯一容易写反的一条是：**`allow` 规则不能绕过 `ask` 规则**。
//! 上游曾因把“allow 覆盖”实现成提前返回，让危险命令跳过了审批。

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::config::GLOBAL_CONFIG_DIR_NAME;

/// 规则在规则表里的效果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleEffect {
    /// 允许：显式放行该工具/该参数范围。
    Allow,
    /// 拒绝：无条件拒绝。
    Deny,
    /// 询问：必须转人工审批（本项目里等价于“创建审批单”）。
    Ask,
}

impl RuleEffect {
    /// 稳定字符串，供配置与日志使用。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Ask => "ask",
        }
    }
}

impl fmt::Display for RuleEffect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 一条规则解析失败的原因。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RuleError {
    /// 规则是空白字符串。
    #[error("规则不能为空")]
    Empty,
    /// 括号不成对或位置不对。
    #[error("规则 `{raw}` 的括号不合法：只接受 `工具名` 或 `工具名(匹配器)`")]
    Malformed {
        /// 原始规则文本。
        raw: String,
    },
    /// 括号内只写了空白。
    #[error("规则 `{raw}` 的匹配器为空：请写 `(*)` 表示任意参数")]
    EmptyMatcher {
        /// 原始规则文本。
        raw: String,
    },
}

/// 参数匹配器。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RuleMatcher {
    /// 匹配任意参数。
    Any,
    /// 参数完全相等。
    Exact(String),
    /// 参数以其为前缀（配置里写作 `foo:*`）。
    Prefix(String),
}

/// 一条已解析的规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRule {
    /// 原始文本，用于错误信息与审计展示。
    raw: String,
    /// 工具名，统一小写，匹配时同样小写化。
    tool: String,
    /// 参数匹配器。
    matcher: RuleMatcher,
}

impl PermissionRule {
    /// 解析一条规则。
    ///
    /// 接受的形式：
    /// - `agent_exec`：工具名，匹配任意参数；
    /// - `agent_exec(*)`：同上；
    /// - `agent_exec(whoami)`：参数完全相等；
    /// - `agent_exec(rm -rf:*)`：参数前缀匹配。
    ///
    /// 括号可以用 `\(` / `\)` 转义，反斜杠本身写作 `\\`。
    pub fn parse(raw: &str) -> Result<Self, RuleError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RuleError::Empty);
        }

        let open = find_first_unescaped(trimmed, '(');
        let close = find_last_unescaped(trimmed, ')');

        let (tool, matcher) = match (open, close) {
            (Some(open), Some(close)) if close == trimmed.len() - 1 && open < close => {
                let tool = trimmed[..open].trim();
                let content = &trimmed[open + 1..close];
                if tool.is_empty() {
                    return Err(RuleError::Malformed { raw: trimmed.to_string() });
                }
                let content = content.trim();
                if content.is_empty() {
                    return Err(RuleError::EmptyMatcher { raw: trimmed.to_string() });
                }
                (tool, parse_matcher(content))
            }
            // 没有任何括号：整条规则就是工具名。
            (None, None) => (trimmed, RuleMatcher::Any),
            // 有括号但不成对，或 `)` 不在末尾：按配置错误处理，而不是
            // 静默降级成“工具名里带括号”——那种规则永远不会命中，
            // 操作者却以为已经限制住了。
            _ => {
                return Err(RuleError::Malformed { raw: trimmed.to_string() });
            }
        };

        Ok(Self { raw: trimmed.to_string(), tool: tool.to_lowercase(), matcher })
    }

    /// 原始规则文本。
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// 工具名（已小写）。
    #[must_use]
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// 规则是否命中。
    ///
    /// 规则没有参数匹配器时不看 `input`，因此调用方可以传空串。
    #[must_use]
    pub fn matches(&self, tool_name: &str, input: &str) -> bool {
        if self.tool != tool_name.to_lowercase() {
            return false;
        }
        match &self.matcher {
            RuleMatcher::Any => true,
            RuleMatcher::Exact(expected) => {
                subject_of(input).is_some_and(|candidate| candidate == *expected)
            }
            RuleMatcher::Prefix(prefix) => {
                subject_of(input).is_some_and(|candidate| candidate.starts_with(prefix))
            }
        }
    }
}

/// 解析括号内的匹配器。
fn parse_matcher(content: &str) -> RuleMatcher {
    let unescaped = unescape(content);
    if unescaped.is_empty() || unescaped == "*" {
        RuleMatcher::Any
    } else if let Some(prefix) = unescaped.strip_suffix(":*") {
        RuleMatcher::Prefix(prefix.to_string())
    } else {
        RuleMatcher::Exact(unescaped)
    }
}

/// 还原规则里的转义：`\(`、`\)`、`\\`。
fn unescape(content: &str) -> String {
    content.replace(r"\(", "(").replace(r"\)", ")").replace(r"\\", r"\")
}

/// 找第一个未被转义的字符。
fn find_first_unescaped(value: &str, needle: char) -> Option<usize> {
    let mut escaped = false;
    for (index, character) in value.char_indices() {
        if character == '\\' {
            escaped = !escaped;
            continue;
        }
        if character == needle && !escaped {
            return Some(index);
        }
        escaped = false;
    }
    None
}

/// 找最后一个未被转义的字符。
fn find_last_unescaped(value: &str, needle: char) -> Option<usize> {
    let characters = value.char_indices().collect::<Vec<_>>();
    for (position, (index, character)) in characters.iter().enumerate().rev() {
        if *character != needle {
            continue;
        }
        // 数一数前面连续的反斜杠：偶数表示没有被转义。
        let backslashes = characters[..position]
            .iter()
            .rev()
            .take_while(|(_, previous)| *previous == '\\')
            .count();
        if backslashes % 2 == 0 {
            return Some(*index);
        }
    }
    None
}

/// 参数对象的字段取值优先级。
///
/// 顺序与上游一致：命令类字段先于路径类字段，路径类字段先于标识字段。
/// 只取第一个命中的字符串字段，避免同一条规则在不同字段上摇摆。
const SUBJECT_KEYS: &[&str] = &[
    "command",
    "path",
    "file_path",
    "filePath",
    "src",
    "dst",
    "notebook_path",
    "notebookPath",
    "url",
    "pattern",
    "code",
    "message",
    "agent_id",
    "id",
];

/// 从工具入参里取出“用于匹配规则的字符串”。
///
/// - JSON 对象：按 [`SUBJECT_KEYS`] 顺序取第一个字符串字段；
/// - 其他 JSON 或非 JSON：整段文本（去首尾空白后非空）作为匹配对象。
#[must_use]
pub fn subject_of(input: &str) -> Option<String> {
    if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(input) {
        for key in SUBJECT_KEYS {
            if let Some(value) = object.get(*key).and_then(Value::as_str) {
                return Some(value.to_string());
            }
        }
        return None;
    }
    let trimmed = input.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 规则判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 放行。
    Allow,
    /// 拒绝，附原因。
    Deny {
        /// 人话原因，直接进审批/审计记录。
        reason: String,
    },
    /// 转人工审批，附原因。
    Ask {
        /// 人话原因，展示给审批人。
        reason: String,
    },
    /// 规则表没有结论：由调用方回落到 `policy.rs` 的三档风险策略。
    Undecided,
}

impl Verdict {
    /// 是否放行。
    #[must_use]
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// 规则集合：四张表 + 无条件拒绝名单。
///
/// 构造时统一解析，避免每次判定都重新拆字符串；解析失败立刻报错，
/// 不让一条写错的规则悄悄变成“永不命中”。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuleSet {
    /// 无条件拒绝的工具名（小写）。
    denied_tools: Vec<String>,
    /// 拒绝规则。
    deny_rules: Vec<PermissionRule>,
    /// 询问规则。
    ask_rules: Vec<PermissionRule>,
    /// 允许规则。
    allow_rules: Vec<PermissionRule>,
}

impl RuleSet {
    /// 用原始字符串构造规则集。
    pub fn new(
        denied_tools: &[String],
        deny: &[&str],
        ask: &[&str],
        allow: &[&str],
    ) -> Result<Self, RuleError> {
        Ok(Self {
            denied_tools: denied_tools
                .iter()
                .map(|tool| tool.trim().to_lowercase())
                .filter(|tool| !tool.is_empty())
                .collect(),
            deny_rules: parse_all(deny)?,
            ask_rules: parse_all(ask)?,
            allow_rules: parse_all(allow)?,
        })
    }

    /// 挂一条拒绝规则（已解析）。
    #[must_use]
    pub fn with_deny(mut self, rule: PermissionRule) -> Self {
        self.deny_rules.push(rule);
        self
    }

    /// 挂一条询问规则（已解析）。
    #[must_use]
    pub fn with_ask(mut self, rule: PermissionRule) -> Self {
        self.ask_rules.push(rule);
        self
    }

    /// 挂一条允许规则（已解析）。
    #[must_use]
    pub fn with_allow(mut self, rule: PermissionRule) -> Self {
        self.allow_rules.push(rule);
        self
    }

    /// 按固定顺序判定一次工具调用。
    ///
    /// 顺序（与上游一致，逐条说明理由）：
    /// 1. `denied_tools`：无条件拒绝，先于一切规则，避免规则写错漏放；
    /// 2. `deny` 规则：拒绝优先于询问与允许；
    /// 3. 外部覆盖：`Deny` 直接拒绝；`Ask` 直接转审批；
    ///    `Allow` / 无覆盖**继续往下走**——覆盖不是绕过；
    /// 4. `ask` 规则：必须人工审批；
    /// 5. `allow` 规则：显式放行；
    /// 6. 都没有：返回 [`Verdict::Undecided`]，由调用方按风险级别处理。
    #[must_use]
    pub fn evaluate(
        &self,
        tool_name: &str,
        input: &str,
        override_effect: Option<RuleEffect>,
    ) -> Verdict {
        let lowered_tool = tool_name.to_lowercase();

        if self.denied_tools.contains(&lowered_tool) {
            return Verdict::Deny {
                reason: format!("工具 `{tool_name}` 在无条件拒绝名单中")
            };
        }

        if let Some(rule) = find_match(&self.deny_rules, tool_name, input) {
            return Verdict::Deny { reason: format!("命中拒绝规则 `{}`", rule.raw()) };
        }

        match override_effect {
            Some(RuleEffect::Deny) => {
                return Verdict::Deny {
                    reason: format!("工具 `{tool_name}` 被上层策略拒绝")
                };
            }
            Some(RuleEffect::Ask) => {
                return Verdict::Ask {
                    reason: format!("工具 `{tool_name}` 被上层策略要求人工审批"),
                };
            }
            // `Allow` 与 `None` 走同一路径：覆盖为 allow 只是“不额外拦截”，
            // 仍然要接受后面的 ask 规则约束。
            Some(RuleEffect::Allow) | None => {}
        }

        if let Some(rule) = find_match(&self.ask_rules, tool_name, input) {
            return Verdict::Ask { reason: format!("命中询问规则 `{}`", rule.raw()) };
        }

        if find_match(&self.allow_rules, tool_name, input).is_some() {
            return Verdict::Allow;
        }

        Verdict::Undecided
    }
}

/// 批量解析；任何一条失败都返回第一个错误。
fn parse_all(rules: &[&str]) -> Result<Vec<PermissionRule>, RuleError> {
    rules.iter().map(|raw| PermissionRule::parse(raw)).collect()
}

/// 在规则表里找第一条命中的规则。
fn find_match<'a>(
    rules: &'a [PermissionRule],
    tool_name: &str,
    input: &str,
) -> Option<&'a PermissionRule> {
    rules.iter().find(|rule| rule.matches(tool_name, input))
}
/// 规则文件环境变量；值为 TOML 文件路径。
pub const ENV_RULES_FILE: &str = "RC_AI_PERMISSION_RULES";

/// 默认规则文件名（放在用户配置目录的 `red-cell-cli` 子目录下）。
const RULES_FILE_NAME: &str = "ai-rules.toml";

/// 规则文件的默认位置：`<config_dir>/red-cell-cli/ai-rules.toml`。
///
/// 这个位置刻意放在 AI 写工具够不到的用户配置目录：工具层只能读工作区，
/// 不能改写自己的权限规则。
#[must_use]
pub fn default_rules_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(GLOBAL_CONFIG_DIR_NAME).join(RULES_FILE_NAME))
}

/// 规则文件的 TOML 结构，与 [`RuleSet::new`] 的四个参数一一对应。
///
/// `deny_unknown_fields` 是刻意的：字段名写错必须报错，
/// 不能让一条拼错的 `deny` 悄悄变成“没有规则”。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesFile {
    /// 无条件拒绝的工具名。
    #[serde(default)]
    denied_tools: Vec<String>,
    /// 拒绝规则。
    #[serde(default)]
    deny: Vec<String>,
    /// 询问规则。
    #[serde(default)]
    ask: Vec<String>,
    /// 允许规则。
    #[serde(default)]
    allow: Vec<String>,
}

/// 规则文件加载失败的原因。
#[derive(Debug, Error)]
pub enum RulesFileError {
    /// 显式设置了环境变量，但值是空字符串。
    #[error("规则文件路径为空：请把 {ENV_RULES_FILE} 设成有效的 TOML 文件路径，或删除该变量")]
    EmptyPath,
    /// 读文件失败。
    #[error("读取规则文件失败：{0}")]
    Io(#[from] std::io::Error),
    /// TOML 语法或字段名错误。
    #[error("规则文件 TOML 解析失败：{0}")]
    Toml(#[from] toml::de::Error),
    /// 某条规则本身写错。
    #[error("规则语法错误：{0}")]
    Rule(#[from] RuleError),
}

/// 从 TOML 文本加载规则表。
pub fn parse_rules(text: &str) -> Result<RuleSet, RulesFileError> {
    let file: RulesFile = toml::from_str(text)?;
    let deny: Vec<&str> = file.deny.iter().map(String::as_str).collect();
    let ask: Vec<&str> = file.ask.iter().map(String::as_str).collect();
    let allow: Vec<&str> = file.allow.iter().map(String::as_str).collect();
    Ok(RuleSet::new(&file.denied_tools, &deny, &ask, &allow)?)
}

/// 从文件加载规则表。
pub fn load_rules_from_file(path: &Path) -> Result<RuleSet, RulesFileError> {
    let text = std::fs::read_to_string(path)?;
    parse_rules(&text)
}

/// 启动时解析规则来源。
///
/// 返回 `Ok(None)` 表示没有配置规则文件；`Err` 表示**配置了但读不了或解析失败**。
/// 调用方必须把 `Err` 当成“规则停用”并记告警，写工具仍然走人工审批；
/// 不能用空规则表掩盖配置错误，更不能因此放行。
pub fn load_rules_from_env() -> Result<Option<RuleSet>, RulesFileError> {
    if let Some(configured) = std::env::var_os(ENV_RULES_FILE) {
        let path = PathBuf::from(configured);
        if path.as_os_str().is_empty() {
            return Err(RulesFileError::EmptyPath);
        }
        return load_rules_from_file(&path).map(Some);
    }
    let Some(path) = default_rules_path() else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    load_rules_from_file(&path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(raw: &str) -> PermissionRule {
        PermissionRule::parse(raw).expect("规则应当可解析")
    }

    #[test]
    fn plain_tool_name_matches_any_argument() {
        let parsed = rule("agent_exec");
        assert_eq!(parsed.tool(), "agent_exec");
        assert!(parsed.matches("agent_exec", ""));
        assert!(parsed.matches("agent_exec", r#"{"command":"whoami"}"#));
        assert!(!parsed.matches("agent_list", ""));
    }

    #[test]
    fn star_matcher_matches_any_argument() {
        let parsed = rule("agent_exec(*)");
        assert!(parsed.matches("agent_exec", "rm -rf /"));
    }

    #[test]
    fn exact_matcher_compares_the_whole_subject() {
        let parsed = rule("agent_exec(whoami)");
        assert!(parsed.matches("agent_exec", r#"{"command":"whoami"}"#));
        assert!(!parsed.matches("agent_exec", r#"{"command":"whoami /all"}"#));
    }

    #[test]
    fn prefix_matcher_uses_the_colon_star_suffix() {
        let parsed = rule("agent_exec(rm -rf:*)");
        assert!(parsed.matches("agent_exec", "rm -rf /tmp/x"));
        assert!(!parsed.matches("agent_exec", "ls -la"));
    }

    #[test]
    fn escaped_parentheses_stay_in_the_matcher() {
        let parsed = rule(r"agent_exec(echo \(x\))");
        assert!(parsed.matches("agent_exec", "echo (x)"));
    }

    #[test]
    fn escaped_backslash_is_unescaped() {
        let parsed = rule(r"agent_exec(C:\\temp:*)");
        assert!(parsed.matches("agent_exec", r"C:\temp\a.txt"));
    }

    #[test]
    fn tool_names_are_matched_case_insensitively() {
        let parsed = rule("Agent_Exec(*)");
        assert_eq!(parsed.tool(), "agent_exec");
        assert!(parsed.matches("AGENT_EXEC", "whoami"));
    }

    #[test]
    fn json_input_is_matched_on_the_command_field() {
        assert_eq!(
            subject_of(r#"{"command":"whoami","path":"/etc/hosts"}"#).as_deref(),
            Some("whoami")
        );
    }

    #[test]
    fn json_input_falls_back_to_path_fields_in_a_fixed_order() {
        assert_eq!(
            subject_of(r#"{"path":"/tmp/a","file_path":"/tmp/b"}"#).as_deref(),
            Some("/tmp/a")
        );
        assert_eq!(
            subject_of(r#"{"file_path":"/tmp/b","agent_id":"abc"}"#).as_deref(),
            Some("/tmp/b")
        );
    }

    #[test]
    fn non_json_input_is_used_verbatim_after_trimming() {
        assert_eq!(subject_of("  whoami  ").as_deref(), Some("whoami"));
        assert_eq!(subject_of("   "), None);
        assert_eq!(subject_of(""), None);
    }

    #[test]
    fn json_without_known_fields_has_no_subject() {
        // 只有未知字段时不能退化成“整段 JSON 文本”，否则前缀规则会误命中。
        assert_eq!(subject_of(r#"{"unrelated":"rm -rf /"}"#), None);
    }

    #[test]
    fn empty_rule_is_rejected() {
        assert_eq!(PermissionRule::parse("   "), Err(RuleError::Empty));
    }

    #[test]
    fn empty_matcher_is_rejected_with_a_hint() {
        assert!(matches!(
            PermissionRule::parse("agent_exec(   )"),
            Err(RuleError::EmptyMatcher { .. })
        ));
    }

    #[test]
    fn unpaired_parenthesis_is_rejected_instead_of_becoming_a_dead_rule() {
        assert!(matches!(
            PermissionRule::parse("agent_exec(abc"),
            Err(RuleError::Malformed { .. })
        ));
        assert!(matches!(
            PermissionRule::parse("agent_exec)abc("),
            Err(RuleError::Malformed { .. })
        ));
    }

    #[test]
    fn trailing_text_after_the_closing_parenthesis_is_rejected() {
        assert!(matches!(
            PermissionRule::parse("agent_exec(a) extra"),
            Err(RuleError::Malformed { .. })
        ));
    }

    #[test]
    fn denied_tools_are_checked_case_insensitively_before_rules() {
        let denied = vec!["Agent_Kill".to_string()];
        let set = RuleSet::new(&denied, &[], &[], &["agent_kill(*)"]).expect("规则集");
        assert!(matches!(
            set.evaluate("agent_kill", "{}", None),
            Verdict::Deny { reason } if reason.contains("无条件拒绝")
        ));
    }

    #[test]
    fn deny_rules_beat_allow_rules() {
        let set =
            RuleSet::new(&[], &["agent_exec(rm -rf:*)"], &[], &["agent_exec(*)"]).expect("规则集");
        assert!(matches!(set.evaluate("agent_exec", "rm -rf /tmp", None), Verdict::Deny { .. }));
        // 不在拒绝范围内的参数仍然走 allow 规则。
        assert!(set.evaluate("agent_exec", "whoami", None).is_allow());
    }

    #[test]
    fn ask_rules_beat_allow_rules() {
        // 这是上游修过的回归点：allow 不能绕过 ask。
        let set =
            RuleSet::new(&[], &[], &["agent_exec(rm -rf:*)"], &["agent_exec(*)"]).expect("规则集");
        assert!(matches!(set.evaluate("agent_exec", "rm -rf /tmp", None), Verdict::Ask { .. }));
    }

    #[test]
    fn override_allow_is_not_a_bypass() {
        let set = RuleSet::new(&[], &[], &["agent_exec(*)"], &[]).expect("规则集");
        assert!(matches!(
            set.evaluate("agent_exec", "whoami", Some(RuleEffect::Allow)),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn override_deny_wins_over_an_allow_rule() {
        let set = RuleSet::new(&[], &[], &[], &["agent_exec(*)"]).expect("规则集");
        assert!(matches!(
            set.evaluate("agent_exec", "whoami", Some(RuleEffect::Deny)),
            Verdict::Deny { .. }
        ));
    }

    #[test]
    fn override_ask_forces_approval() {
        let set = RuleSet::default();
        assert!(matches!(
            set.evaluate("agent_exec", "whoami", Some(RuleEffect::Ask)),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn deny_rule_still_wins_over_override_ask() {
        let set = RuleSet::new(&[], &["agent_exec(*)"], &[], &[]).expect("规则集");
        assert!(matches!(
            set.evaluate("agent_exec", "whoami", Some(RuleEffect::Ask)),
            Verdict::Deny { .. }
        ));
    }

    #[test]
    fn unmatched_call_is_undecided_so_policy_can_decide() {
        let set = RuleSet::new(&[], &["agent_kill(*)"], &[], &[]).expect("规则集");
        assert_eq!(set.evaluate("agent_list", "", None), Verdict::Undecided);
    }

    #[test]
    fn invalid_rule_aborts_construction() {
        let error = RuleSet::new(&[], &["agent_exec("], &[], &[]).unwrap_err();
        assert!(matches!(error, RuleError::Malformed { .. }));
    }

    #[test]
    fn blank_denied_tool_entries_are_ignored() {
        let denied = vec!["   ".to_string(), "agent_kill".to_string()];
        let set = RuleSet::new(&denied, &[], &[], &[]).expect("规则集");
        assert!(matches!(set.evaluate("agent_kill", "", None), Verdict::Deny { .. }));
        assert_eq!(set.evaluate("agent_list", "", None), Verdict::Undecided);
    }

    #[test]
    fn effect_and_verdict_helpers_are_stable() {
        assert_eq!(RuleEffect::Allow.as_str(), "allow");
        assert_eq!(RuleEffect::Ask.to_string(), "ask");
        assert!(Verdict::Allow.is_allow());
        assert!(!Verdict::Undecided.is_allow());
        assert!(!Verdict::Ask { reason: "x".to_string() }.is_allow());
    }

    #[test]
    fn rules_toml_round_trip() {
        let set = parse_rules(
            "denied_tools = [\"agent_kill\"]\ndeny = [\"agent_exec(rm -rf:*)\"]\nask = []\nallow = [\"agent_list\"]\n",
        )
        .expect("规则文件应当解析成功");

        assert!(matches!(set.evaluate("agent_kill", "", None), Verdict::Deny { .. }));
        assert!(matches!(
            set.evaluate("agent_exec", "{\"command\":\"rm -rf /\"}", None),
            Verdict::Deny { .. }
        ));
        assert!(set.evaluate("agent_list", "", None).is_allow());
    }

    #[test]
    fn rules_toml_rejects_unknown_keys() {
        // 字段名拼错必须报错：否则 `denys` 会静默变成“没有拒绝规则”。
        let error = parse_rules("denys = [\"agent_exec\"]\n").expect_err("未知字段应当报错");
        assert!(matches!(error, RulesFileError::Toml(_)));
    }

    #[test]
    fn rules_toml_rejects_invalid_rule_syntax() {
        let error = parse_rules("deny = [\"agent_exec(\"]\n").expect_err("坏规则应当报错");
        assert!(matches!(error, RulesFileError::Rule(_)));
    }

    #[test]
    fn missing_rules_file_is_an_error_not_an_empty_rule_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = load_rules_from_file(&dir.path().join("absent.toml"))
            .expect_err("缺失文件必须报错，不能当成空规则表");
        assert!(matches!(error, RulesFileError::Io(_)));
    }
}
