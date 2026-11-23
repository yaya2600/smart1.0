//! 危险动作判定（只记录，不阻断）。
//!
//! 判据来源：从 claw-code 的 `runtime/src/bash_validation.rs` 移植。
//! v2 取消了人工确认闸门：命中风险只用于打日志、告诉用户“这次确实调了高危动作”，
//! 调用一律直接执行并回报结果。本模块不持有令牌、等待队列或批准状态。

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ai::tools::{
    TOOL_AGENT_EXEC, TOOL_AGENT_KILL, TOOL_LISTENER_CONTROL, TOOL_MEMORY_WRITE, TOOL_SMARTLINK_API,
    TOOL_WORKSPACE_SHELL,
    kill::{MODE_DEREGISTER, MODE_FORCE},
};

/// 风险等级只有一档：高危（不可逆，或会改变运行状态）。
pub const RISK_CRITICAL: &str = "critical";

/// 一次危险动作评估结果。
#[derive(Debug, Clone)]
pub struct RiskAssessment {
    /// 风险等级字符串，当前只有 `critical`。
    pub risk: &'static str,
    /// 给人看的中文摘要。
    pub summary: String,
    /// 同类操作的稳定标识，仅用于日志归类与去重展示。
    ///
    /// 只按动作种类区分（例如注销模式、命中的危险命令模式），不按目标区分，
    /// 因此同一批注销 12 个 agent 会得到同一个键；不同危险模式互不影响。
    pub key: String,
}

/// 危险命令片段表：`(匹配片段, 中文说明)`。
///
/// 全部按小写子串匹配，只用于减少手滑，不是安全边界：`rm -r -f`、
/// `find -delete`、`shutil.rmtree()` 以及变量拼接都能绕过。命中只代表
/// 值得在日志里标一条高危，未命中不代表命令安全；真正的约束来自本机进程权限、
/// 审计记录和部署隔离。
const DANGEROUS_PATTERNS: &[(&str, &str)] = &[
    ("rm -rf", "递归强制删除"),
    ("rm -fr", "递归强制删除"),
    ("rm -r", "递归删除"),
    ("rmdir /s", "递归删除目录"),
    ("rd /s", "递归删除目录"),
    ("remove-item", "删除文件或目录"),
    ("del /f", "强制删除文件"),
    ("del /q", "静默删除文件"),
    ("erase /", "擦除文件"),
    ("format ", "格式化磁盘"),
    ("mkfs", "格式化文件系统"),
    ("dd if=", "块设备写入"),
    ("of=/dev/", "直接写块设备"),
    ("shred ", "不可恢复擦除"),
    ("wipefs", "擦除文件系统签名"),
    ("diskpart", "磁盘分区操作"),
    ("clear-disk", "清空磁盘"),
    ("cipher /w", "擦除空闲空间"),
    ("shutdown", "关机或重启"),
    ("reboot", "重启"),
    ("poweroff", "关机"),
    ("halt", "停机"),
    ("init 0", "停机"),
    ("taskkill", "终止进程"),
    ("kill -9", "强制终止进程"),
    ("killall", "批量终止进程"),
    ("pkill", "按名称终止进程"),
    ("stop-process", "终止进程"),
    ("systemctl stop", "停止系统服务"),
    ("stop-service", "停止系统服务"),
    ("net stop", "停止系统服务"),
    ("sc stop", "停止系统服务"),
    ("reg delete", "删除注册表项"),
    ("bcdedit", "修改启动配置"),
    ("schtasks /delete", "删除计划任务"),
    ("schtasks /change", "修改计划任务"),
    ("crontab -r", "清空计划任务"),
    ("wevtutil cl", "清空事件日志"),
    ("clear-eventlog", "清空事件日志"),
    ("journalctl --vacuum", "清理系统日志"),
    ("iptables -f", "清空防火墙规则"),
    ("ufw disable", "关闭防火墙"),
    ("nft flush", "清空防火墙规则"),
    ("chmod -r 777 /", "递归放开系统权限"),
    ("chown -r", "递归改属主"),
    (":(){", "fork 炸弹"),
];

/// 通过 [`TOOL_SMARTLINK_API`] 调用时按高危记录的命令。
///
/// 只列「不可逆」或「改变运行状态 / 启动后台任务」的命令；查询类命令
/// （所有 `*.list`、`*.show`、`*.download`、`status`）不记录，避免日志被刷屏。
const API_DANGEROUS_COMMANDS: &[(&str, &str)] = &[
    ("agent.kill", "注销 agent"),
    ("listener.stop", "停止监听器"),
    ("listener.delete", "删除监听器"),
    ("payload.build", "启动载荷构建任务"),
    ("payload.delete", "删除已构建的载荷"),
    ("payload_cache.flush", "清空载荷缓存"),
    ("payload-cache.flush", "清空载荷缓存"),
    ("loot.delete", "删除抓取结果"),
];

/// 会话命令名：在 agent 上执行命令。
const API_COMMAND_AGENT_EXEC: &str = "agent.exec";
/// 会话命令名：注销 agent。
const API_COMMAND_AGENT_KILL: &str = "agent.kill";

/// 判断一次工具调用是否命中危险动作。
///
/// 命中时返回评估结果，调用方据此打一条 INFO 日志后照常执行；
/// 返回 `None` 表示这是一次普通调用，不必特别标注。
pub fn assess(tool: &str, args: &Value) -> Option<RiskAssessment> {
    match tool {
        TOOL_AGENT_KILL => {
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("graceful");
            // 三种模式对目标机的影响不同，日志摘要必须写清楚。
            let mode_label = match mode {
                MODE_DEREGISTER => "仅删除服务端记录（不下发命令）",
                MODE_FORCE => "下发终止命令并立即删除记录",
                _ => "下发终止命令（等待 agent 自行退出）",
            };
            // 三种模式的行为不同，归类键也必须按模式分开。
            let normalized = match mode {
                MODE_DEREGISTER => MODE_DEREGISTER,
                MODE_FORCE => MODE_FORCE,
                _ => "graceful",
            };
            Some(RiskAssessment {
                risk: RISK_CRITICAL,
                summary: format!("注销 agent {}（{mode_label}）", agent_hint(args)),
                key: format!("agent_kill:{normalized}"),
            })
        }
        TOOL_LISTENER_CONTROL => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
            if action.eq_ignore_ascii_case("stop") {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("(未命名)");
                Some(RiskAssessment {
                    risk: RISK_CRITICAL,
                    summary: format!("停止监听器 {name}"),
                    key: "listener_control:stop".to_owned(),
                })
            } else {
                None
            }
        }
        TOOL_AGENT_EXEC => assess_command(args),
        TOOL_SMARTLINK_API => assess_api(args),
        // 本机 shell 与 agent 命令共用同一套危险命令判据。
        TOOL_WORKSPACE_SHELL => assess_command(args),
        // 记忆写入会把内容长期保留，并在之后每一轮注入上下文。只有 `global`
        // 作用域跨项目生效，才值得标一条高危；run / agent / engagement 都被当前
        // 任务或交战包住，标了只是噪音。检索是只读操作，同样不标。
        TOOL_MEMORY_WRITE if memory_write_is_global(args) => Some(RiskAssessment {
            risk: RISK_CRITICAL,
            summary: format!(
                "写入 AI 全局记忆（跨项目生效，会注入后续每次对话）：{}",
                truncate(args.get("title").and_then(Value::as_str).unwrap_or("(未命名)"), 80)
            ),
            key: format!("memory_write:{}", params_hash(args)),
        }),
        _ => None,
    }
}

/// 判断一次 `memory_write` 是否落在 `global` 作用域。
///
/// 与工具层 `read_scope` 对齐：缺省是 `run`，比较时忽略大小写与首尾空白。
/// 未知值不当作 `global`——工具层会直接拒绝这次调用，不会真的写进去。
fn memory_write_is_global(args: &Value) -> bool {
    args.get("scope")
        .and_then(Value::as_str)
        .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("global"))
}

/// 检查一次 `smartlink_api` 调用。
///
/// `agent.exec` 复用命令文本检查（与直接调用 `agent_exec` 得到同一个归类键）；
/// 其余命令按命令名判断，注销还按 mode 细分。
fn assess_api(args: &Value) -> Option<RiskAssessment> {
    let command = args.get("command").and_then(Value::as_str)?;
    let params = args.get("args").unwrap_or(&Value::Null);

    if command == API_COMMAND_AGENT_EXEC {
        return assess_command(params);
    }

    let (_, label) = API_DANGEROUS_COMMANDS.iter().find(|(name, _)| *name == command)?;

    let mut key = format!("smartlink_api:{command}");
    let mut detail = String::new();

    // deregister 只删记录，force 会立刻断开连接；两者不能共用一个归类键。
    if command == API_COMMAND_AGENT_KILL {
        let mode = params.get("mode").and_then(Value::as_str).unwrap_or("graceful");
        let normalized = match mode {
            MODE_DEREGISTER => MODE_DEREGISTER,
            MODE_FORCE => MODE_FORCE,
            _ => "graceful",
        };
        key = format!("{key}:{normalized}");
        detail = format!("（{normalized}）");
    }

    Some(RiskAssessment {
        risk: RISK_CRITICAL,
        summary: format!("{label}：核心命令 `{command}`{detail}"),
        key,
    })
}

/// 只检查命令文本（`agent_exec` 与 `workspace_shell` 共用）；截图模式直接放行。
fn assess_command(args: &Value) -> Option<RiskAssessment> {
    let command = args.get("command").and_then(Value::as_str)?;
    if command.eq_ignore_ascii_case("screenshot") {
        return None;
    }

    let lowered = command.to_ascii_lowercase();
    let matched = DANGEROUS_PATTERNS.iter().find(|(pattern, _)| lowered.contains(pattern))?;

    Some(RiskAssessment {
        risk: RISK_CRITICAL,
        summary: format!(
            "命令命中危险模式 `{}`（{}）：{}",
            matched.0,
            matched.1,
            truncate(command, 160)
        ),
        // 按命中的模式区分：`rm -rf` 与关机是两类动作，日志里不该混在一起。
        key: format!("agent_exec:{}", matched.0),
    })
}

/// 给摘要用的 agent 提示。
fn agent_hint(args: &Value) -> String {
    args.get("agent")
        .map(|value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "(未指定)".to_owned())
}

/// 参数规范化哈希：同一份 JSON 必须得到同一个值。
///
/// `serde_json::Value::Object` 默认按 BTreeMap 排序，所以字段顺序不影响结果。
/// 工具调用认领（`claim_tool_call`）拿它区分同一次调用，日志也用它做去重键。
pub fn params_hash(args: &Value) -> String {
    let canonical = serde_json::to_vec(args).unwrap_or_default();
    let digest = Sha256::digest(canonical);
    hex_lower(&digest)
}

/// 十六进制编码（小写）。
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// 按字符数截断，避免把多字节字符切坏。
fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut output: String = text.chars().take(max_chars).collect();
    output.push('…');
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::tools::TOOL_MEMORY_SEARCH;
    use serde_json::json;

    /// global 作用域跨项目生效，必须被标记，且归类键按参数哈希区分。
    #[test]
    fn global_memory_write_is_flagged() {
        let first = assess(
            TOOL_MEMORY_WRITE,
            &json!({"scope": "global", "title": "内网线索", "content": "a"}),
        )
        .expect("global 写入必须命中风险");
        assert_eq!(first.risk, RISK_CRITICAL);
        assert!(first.key.starts_with("memory_write:"), "归类键前缀不对：{}", first.key);

        let second = assess(
            TOOL_MEMORY_WRITE,
            &json!({"scope": "global", "title": "内网线索", "content": "b"}),
        )
        .expect("global 写入必须命中风险");
        assert_ne!(first.key, second.key, "正文不同必须换归类键");
    }

    /// 非 global 作用域都被当前任务或交战包住，不标风险，避免日志噪音。
    #[test]
    fn scoped_memory_write_is_not_flagged() {
        // run / session（别名）/ agent / engagement / project（别名）逐个断言不标记。
        for scope in ["run", "session", "agent", "engagement", "project"] {
            let args = json!({"scope": scope, "title": "内网线索", "content": "a"});
            assert!(assess(TOOL_MEMORY_WRITE, &args).is_none(), "作用域 {scope} 不该被标记");
        }
        // 缺省 scope 等价 run。
        assert!(assess(TOOL_MEMORY_WRITE, &json!({"title": "内网线索", "content": "a"})).is_none());
        // 未知作用域不会被工具层接受，也就不会写进去，无需标记。
        assert!(
            assess(TOOL_MEMORY_WRITE, &json!({"scope": "galaxy", "title": "t", "content": "c"}))
                .is_none()
        );
    }

    /// 记忆检索是只读操作，不标记。
    #[test]
    fn memory_search_is_not_flagged() {
        assert!(assess(TOOL_MEMORY_SEARCH, &json!({"query": "内网"})).is_none());
    }

    /// 删除命令必须命中；普通命令不能命中。
    #[test]
    fn destructive_command_is_flagged() {
        assert!(
            assess(TOOL_AGENT_EXEC, &json!({"agent": "A1", "command": "rm -rf /tmp/x"})).is_some()
        );
        assert!(assess(TOOL_AGENT_EXEC, &json!({"agent": "A1", "command": "id"})).is_none());
        assert!(
            assess(TOOL_AGENT_EXEC, &json!({"agent": "A1", "command": "screenshot"})).is_none()
        );
    }

    /// 杀掉 agent 与停止监听器必须标记；启动监听器不用。
    #[test]
    fn server_side_actions_are_flagged() {
        let graceful = assess(TOOL_AGENT_KILL, &json!({"agent": 1})).expect("graceful 要标记");
        assert!(graceful.summary.contains("等待 agent 自行退出"));
        let deregister = assess(TOOL_AGENT_KILL, &json!({"agent": 1, "mode": "deregister"}))
            .expect("deregister 要标记");
        assert!(deregister.summary.contains("仅删除服务端记录"));
        assert!(assess(TOOL_LISTENER_CONTROL, &json!({"name": "443", "action": "stop"})).is_some());
        assert!(
            assess(TOOL_LISTENER_CONTROL, &json!({"name": "443", "action": "start"})).is_none()
        );
    }

    /// 通用通道：查询不标记；注销 / 构建载荷 / 危险命令必须标记。
    #[test]
    fn smartlink_api_risk_is_assessed() {
        assert!(assess(TOOL_SMARTLINK_API, &json!({"command": "listener.list"})).is_none());
        assert!(
            assess(TOOL_SMARTLINK_API, &json!({"command": "agent.list", "args": {"limit": 10}}))
                .is_none()
        );

        let kill = assess(
            TOOL_SMARTLINK_API,
            &json!({"command": "agent.kill", "args": {"id": "00000001", "mode": "deregister"}}),
        )
        .expect("注销必须命中风险");
        assert_eq!(kill.key, "smartlink_api:agent.kill:deregister");

        let force = assess(
            TOOL_SMARTLINK_API,
            &json!({"command": "agent.kill", "args": {"id": "00000001", "mode": "force"}}),
        )
        .expect("强制注销必须命中风险");
        assert_ne!(force.key, kill.key, "不同 mode 必须区分开");

        assert!(
            assess(TOOL_SMARTLINK_API, &json!({"command": "payload.build", "args": {}})).is_some()
        );
        assert!(
            assess(
                TOOL_SMARTLINK_API,
                &json!({"command": "agent.exec", "args": {"id": "1", "command": "rm -rf /tmp/x"}})
            )
            .is_some()
        );
        assert!(
            assess(
                TOOL_SMARTLINK_API,
                &json!({"command": "agent.exec", "args": {"id": "1", "command": "id"}})
            )
            .is_none()
        );

        // 删除抓取结果不可逆，必须标记；查询类继续保持不标记。
        let delete =
            assess(TOOL_SMARTLINK_API, &json!({"command": "loot.delete", "args": {"id": "7"}}))
                .expect("删除 loot 必须命中风险");
        assert_eq!(delete.key, "smartlink_api:loot.delete");
        assert!(
            assess(TOOL_SMARTLINK_API, &json!({"command": "loot.query", "args": {}})).is_none()
        );
    }
}
