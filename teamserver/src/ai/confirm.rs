//! 危险动作判定与一次性确认令牌。
//!
//! 判据来源：从 claw-code 的 `runtime/src/bash_validation.rs` 移植。
//! 这里只保留“是否需要人工点一下”的
//! 最小集合，不做审批队列、不落库。
//!
//! 令牌是无状态的：
//! `HMAC-SHA256(server_secret, run_id | tool | params_hash | operator | exp)`，
//! 60 秒过期。服务端只在 run 挂起时保存待确认调用，确认后立即丢弃。

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::ai::tools::{
    TOOL_AGENT_EXEC, TOOL_AGENT_KILL, TOOL_LISTENER_CONTROL, TOOL_MEMORY_WRITE,
    TOOL_TEAMSERVER_API, TOOL_WORKSPACE_SHELL,
    kill::{MODE_DEREGISTER, MODE_FORCE},
};

/// 确认令牌有效期（秒）。
pub const CONFIRM_TOKEN_TTL_SECS: u64 = 60;

/// 等待人工确认的上限（秒）；超时按取消处理。
pub const CONFIRM_WAIT_SECS: u64 = 120;

/// 风险等级只有一档：需要确认。
pub const RISK_CRITICAL: &str = "critical";

/// 确认令牌里的 HMAC 类型。
type ConfirmMac = Hmac<Sha256>;

/// 一次危险动作评估结果。
#[derive(Debug, Clone)]
pub struct RiskAssessment {
    /// 风险等级字符串，当前只有 `critical`。
    pub risk: &'static str,
    /// 给人看的中文摘要。
    pub summary: String,
    /// 同类操作的稳定标识，用于「本次任务内不再询问」。
    ///
    /// 只按动作种类区分（例如注销模式、命中的危险命令模式），不按目标区分，
    /// 因此同一批注销 12 个 agent 可以共用一次批准；不同危险模式互不影响。
    pub key: String,
}

/// 危险命令片段表：`(匹配片段, 中文说明)`。
///
/// 全部按小写子串匹配，只用于减少手滑，不是安全边界：`rm -r -f`、
/// `find -delete`、`shutil.rmtree()` 以及变量拼接都能绕过。命中只代表
/// 需要提醒操作员核对，未命中不代表命令安全；真正的约束来自发起者角色、
/// 进程权限、审计记录和部署隔离。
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

/// 通过 [`TOOL_TEAMSERVER_API`] 调用时必须人工确认的命令。
///
/// 只列「不可逆」或「改变访问控制 / 启动后台任务」的命令；查询类命令
/// （所有 `*.list`、`*.show`、`*.download`、`status`、`audit.*`）直接放行。
const API_DANGEROUS_COMMANDS: &[(&str, &str)] = &[
    ("agent.kill", "注销 agent"),
    ("listener.stop", "停止监听器"),
    ("listener.delete", "删除监听器"),
    ("listener.set_access", "修改监听器访问控制"),
    ("operator.create", "新建操作员"),
    ("operator.delete", "删除操作员"),
    ("operator.set_role", "修改操作员角色"),
    ("operator.set_agent_groups", "修改操作员可见的 agent 分组"),
    ("operator.logout", "强制注销在线操作员"),
    ("audit.purge", "按保留期清理审计日志"),
    ("payload.build", "启动载荷构建任务"),
    ("payload.delete", "删除已构建的载荷"),
    ("payload_cache.flush", "清空载荷缓存"),
    ("payload-cache.flush", "清空载荷缓存"),
];

/// 会话命令名：在 agent 上执行命令。
const API_COMMAND_AGENT_EXEC: &str = "agent.exec";
/// 会话命令名：注销 agent。
const API_COMMAND_AGENT_KILL: &str = "agent.kill";

/// 判断一次工具调用是否必须人工确认。
pub fn assess(tool: &str, args: &Value) -> Option<RiskAssessment> {
    match tool {
        TOOL_AGENT_KILL => {
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("graceful");
            // 三种模式对目标机的影响不同，确认框必须写清楚。
            let mode_label = match mode {
                MODE_DEREGISTER => "仅删除服务端记录（不下发命令）",
                MODE_FORCE => "下发终止命令并立即删除记录",
                _ => "下发终止命令（等待 agent 自行退出）",
            };
            // 三种模式的行为不同，自动批准也必须按模式分开。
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
        TOOL_TEAMSERVER_API => assess_api(args),
        // 本机 shell 与 agent 命令共用同一套危险命令判据。
        TOOL_WORKSPACE_SHELL => assess_command(args),
        // 记忆写入会把内容长期保留，并在之后每一轮注入上下文。只有 `global`
        // 作用域跨项目生效，才需要人工确认；run / agent / engagement 都被当前
        // 任务或交战包住，自动放行，避免每写一条记忆都打断连续操作。
        // 检索是只读操作，同样不进入确认队列。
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

/// 检查一次 `teamserver_api` 调用。
///
/// `agent.exec` 复用命令文本检查（命中的危险模式与直接调用 `agent_exec`
/// 共用批准键）；其余命令按命令名判断，注销还按 mode 细分。
fn assess_api(args: &Value) -> Option<RiskAssessment> {
    let command = args.get("command").and_then(Value::as_str)?;
    let params = args.get("args").unwrap_or(&Value::Null);

    if command == API_COMMAND_AGENT_EXEC {
        return assess_command(params);
    }

    let (_, label) = API_DANGEROUS_COMMANDS.iter().find(|(name, _)| *name == command)?;

    let mut key = format!("teamserver_api:{command}");
    let mut detail = String::new();

    // deregister 只删记录，force 会立刻断开连接；两者不能共用一个批准。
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
        summary: format!("{label}：teamserver 命令 `{command}`{detail}"),
        key,
    })
}

/// 只检查 `agent_exec` 的命令文本；截图模式直接放行。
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
        // 按命中的模式区分：批准 `rm -rf` 不等于批准关机。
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
pub fn params_hash(args: &Value) -> String {
    let canonical = serde_json::to_vec(args).unwrap_or_default();
    let digest = Sha256::digest(canonical);
    hex_lower(&digest)
}

/// 签发确认令牌，返回 `{exp}.{hex}`。
///
/// # Errors
///
/// HMAC 初始化理论上不会失败；失败时返回可读错误而不是 panic。
pub fn issue_token(
    secret: &[u8; 32],
    run_id: &str,
    tool: &str,
    args: &Value,
    operator: &str,
    exp_secs: u64,
) -> Result<String, String> {
    let digest = sign(secret, run_id, tool, args, operator, exp_secs)?;
    Ok(format!("{exp_secs}.{}", hex_lower(&digest)))
}

/// 校验确认令牌：签名一致、未过期、绑定字段一致。
///
/// 比较使用恒定时间，避免通过响应时间猜签名。
pub fn verify_token(
    secret: &[u8; 32],
    token: &str,
    run_id: &str,
    tool: &str,
    args: &Value,
    operator: &str,
    now_secs: u64,
) -> bool {
    let Some((exp_raw, provided)) = token.split_once('.') else {
        return false;
    };
    let Ok(exp_secs) = exp_raw.parse::<u64>() else {
        return false;
    };
    if exp_secs < now_secs {
        return false;
    }
    let Ok(expected) = sign(secret, run_id, tool, args, operator, exp_secs) else {
        return false;
    };

    let Some(provided_bytes) = decode_hex(provided) else {
        return false;
    };
    provided_bytes.len() == expected.len() && provided_bytes.ct_eq(&expected).into()
}

/// 批量调用的规范作用域：`工具#参数哈希`，按调用顺序用 `;` 连接。
///
/// 顺序参与签名，因此重排、增删任意一条都会导致令牌校验失败。
pub fn batch_scope(calls: &[(String, Value)]) -> String {
    let mut parts = Vec::with_capacity(calls.len());
    for (tool, args) in calls {
        parts.push(format!("{tool}#{}", params_hash(args)));
    }
    parts.join(";")
}

/// 签发批量确认令牌，返回 `{exp}.{hex}`。
///
/// 与单条令牌使用同一套 HMAC 结构，但 subject 固定为 `batch`，
/// 作用域覆盖全部调用，避免复用到别的批次。
///
/// # Errors
///
/// HMAC 初始化理论上不会失败；失败时返回可读错误而不是 panic。
pub fn issue_batch_token(
    secret: &[u8; 32],
    run_id: &str,
    calls: &[(String, Value)],
    operator: &str,
    exp_secs: u64,
) -> Result<String, String> {
    let scope = batch_scope(calls);
    let digest = sign_scope(secret, run_id, "batch", &scope, operator, exp_secs)?;
    Ok(format!("{exp_secs}.{}", hex_lower(&digest)))
}

/// 校验批量确认令牌。
pub fn verify_batch_token(
    secret: &[u8; 32],
    token: &str,
    run_id: &str,
    calls: &[(String, Value)],
    operator: &str,
    now_secs: u64,
) -> bool {
    let Some((exp_raw, provided)) = token.split_once('.') else {
        return false;
    };
    let Ok(exp_secs) = exp_raw.parse::<u64>() else {
        return false;
    };
    if exp_secs < now_secs {
        return false;
    }
    let scope = batch_scope(calls);
    let Ok(expected) = sign_scope(secret, run_id, "batch", &scope, operator, exp_secs) else {
        return false;
    };
    let Some(provided_bytes) = decode_hex(provided) else {
        return false;
    };
    provided_bytes.len() == expected.len() && provided_bytes.ct_eq(&expected).into()
}

/// 计算 HMAC 原始字节。
fn sign(
    secret: &[u8; 32],
    run_id: &str,
    tool: &str,
    args: &Value,
    operator: &str,
    exp_secs: u64,
) -> Result<[u8; 32], String> {
    sign_scope(secret, run_id, tool, &params_hash(args), operator, exp_secs)
}

/// 通用签名：`run | subject | scope | operator | exp`。
fn sign_scope(
    secret: &[u8; 32],
    run_id: &str,
    subject: &str,
    scope: &str,
    operator: &str,
    exp_secs: u64,
) -> Result<[u8; 32], String> {
    let mut mac = ConfirmMac::new_from_slice(secret)
        .map_err(|error| format!("确认令牌 HMAC 初始化失败：{error}"))?;
    mac.update(run_id.as_bytes());
    mac.update(b"|");
    mac.update(subject.as_bytes());
    mac.update(b"|");
    mac.update(scope.as_bytes());
    mac.update(b"|");
    mac.update(operator.as_bytes());
    mac.update(b"|");
    mac.update(exp_secs.to_string().as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut output = [0_u8; 32];
    output.copy_from_slice(&digest);
    Ok(output)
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

/// 十六进制解码；长度必须是偶数。
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    let raw = text.as_bytes();
    let mut index = 0;
    while index < raw.len() {
        let high = (raw[index] as char).to_digit(16)?;
        let low = (raw[index + 1] as char).to_digit(16)?;
        bytes.push(((high << 4) | low) as u8);
        index += 2;
    }
    Some(bytes)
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

/// 当前 Unix 秒。
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// 当前 Unix 毫秒。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::tools::TOOL_MEMORY_SEARCH;
    use serde_json::json;

    /// global 作用域跨项目生效，必须进确认队列，且批准键按参数哈希区分。
    #[test]
    fn global_memory_write_needs_confirmation() {
        let first = assess(
            TOOL_MEMORY_WRITE,
            &json!({"scope": "global", "title": "内网线索", "content": "a"}),
        )
        .expect("global 写入必须确认");
        assert_eq!(first.risk, RISK_CRITICAL);
        assert!(first.key.starts_with("memory_write:"), "批准键前缀不对：{}", first.key);

        let second = assess(
            TOOL_MEMORY_WRITE,
            &json!({"scope": "global", "title": "内网线索", "content": "b"}),
        )
        .expect("global 写入必须确认");
        assert_ne!(first.key, second.key, "正文不同必须换批准键");
    }

    /// 非 global 作用域都被当前任务或交战包住，自动放行，不打断连续操作。
    #[test]
    fn scoped_memory_write_skips_confirmation() {
        // run / session（别名）/ agent / engagement / project（别名）逐个断言放行。
        for scope in ["run", "session", "agent", "engagement", "project"] {
            let args = json!({"scope": scope, "title": "内网线索", "content": "a"});
            assert!(assess(TOOL_MEMORY_WRITE, &args).is_none(), "作用域 {scope} 不该进确认队列");
        }
        // 缺省 scope 等价 run。
        assert!(assess(TOOL_MEMORY_WRITE, &json!({"title": "内网线索", "content": "a"})).is_none());
        // 未知作用域不会被工具层接受，也就不会写进去，无需确认。
        assert!(
            assess(TOOL_MEMORY_WRITE, &json!({"scope": "galaxy", "title": "t", "content": "c"}))
                .is_none()
        );
    }

    /// 记忆检索是只读操作，自动执行，不打断流程。
    #[test]
    fn memory_search_runs_without_confirmation() {
        assert!(assess(TOOL_MEMORY_SEARCH, &json!({"query": "内网"})).is_none());
    }

    /// 测试密钥。
    fn secret() -> [u8; 32] {
        [7_u8; 32]
    }

    /// 删除命令必须命中；普通命令不能命中。
    #[test]
    fn destructive_command_needs_confirm() {
        assert!(
            assess(TOOL_AGENT_EXEC, &json!({"agent": "A1", "command": "rm -rf /tmp/x"})).is_some()
        );
        assert!(assess(TOOL_AGENT_EXEC, &json!({"agent": "A1", "command": "id"})).is_none());
        assert!(
            assess(TOOL_AGENT_EXEC, &json!({"agent": "A1", "command": "screenshot"})).is_none()
        );
    }

    /// 杀掉 agent 与停止监听器必须确认；启动监听器不用。
    #[test]
    fn server_side_actions_need_confirm() {
        let graceful = assess(TOOL_AGENT_KILL, &json!({"agent": 1})).expect("graceful 需要确认");
        assert!(graceful.summary.contains("等待 agent 自行退出"));
        let deregister = assess(TOOL_AGENT_KILL, &json!({"agent": 1, "mode": "deregister"}))
            .expect("deregister 需要确认");
        assert!(deregister.summary.contains("仅删除服务端记录"));
        assert!(assess(TOOL_LISTENER_CONTROL, &json!({"name": "443", "action": "stop"})).is_some());
        assert!(
            assess(TOOL_LISTENER_CONTROL, &json!({"name": "443", "action": "start"})).is_none()
        );
    }

    /// 通用通道：查询放行；注销 / 构建载荷 / 危险命令必须确认。
    #[test]
    fn teamserver_api_risk_is_assessed() {
        assert!(assess(TOOL_TEAMSERVER_API, &json!({"command": "listener.list"})).is_none());
        assert!(
            assess(TOOL_TEAMSERVER_API, &json!({"command": "agent.list", "args": {"limit": 10}}))
                .is_none()
        );

        let kill = assess(
            TOOL_TEAMSERVER_API,
            &json!({"command": "agent.kill", "args": {"id": "00000001", "mode": "deregister"}}),
        )
        .expect("注销需要确认");
        assert_eq!(kill.key, "teamserver_api:agent.kill:deregister");

        let force = assess(
            TOOL_TEAMSERVER_API,
            &json!({"command": "agent.kill", "args": {"id": "00000001", "mode": "force"}}),
        )
        .expect("强制注销需要确认");
        assert_ne!(force.key, kill.key, "不同 mode 不能共用批准");

        assert!(
            assess(TOOL_TEAMSERVER_API, &json!({"command": "payload.build", "args": {}})).is_some()
        );
        assert!(
            assess(
                TOOL_TEAMSERVER_API,
                &json!({"command": "agent.exec", "args": {"id": "1", "command": "rm -rf /tmp/x"}})
            )
            .is_some()
        );
        assert!(
            assess(
                TOOL_TEAMSERVER_API,
                &json!({"command": "agent.exec", "args": {"id": "1", "command": "id"}})
            )
            .is_none()
        );
    }

    /// 批量令牌覆盖批次内全部调用：增删、重排、改参数都必须失败。
    #[test]
    fn batch_token_covers_whole_batch() {
        let secret = secret();
        let now = now_secs();
        let calls = vec![
            ("agent_kill".to_owned(), json!({"agent": "A1", "mode": "deregister"})),
            ("agent_kill".to_owned(), json!({"agent": "A2", "mode": "deregister"})),
        ];
        let token = issue_batch_token(&secret, "run-1", &calls, "alice", now + 60).expect("token");
        assert!(verify_batch_token(&secret, &token, "run-1", &calls, "alice", now));

        let mut extra = calls.clone();
        extra.push(("agent_kill".to_owned(), json!({"agent": "A3"})));
        assert!(!verify_batch_token(&secret, &token, "run-1", &extra, "alice", now));

        let mut reordered = calls.clone();
        reordered.reverse();
        assert!(!verify_batch_token(&secret, &token, "run-1", &reordered, "alice", now));

        let mut changed = calls.clone();
        changed[0].1 = json!({"agent": "A9", "mode": "deregister"});
        assert!(!verify_batch_token(&secret, &token, "run-1", &changed, "alice", now));
    }

    /// 令牌绑定 run、工具、参数、操作员，任一变化都必须失败。
    #[test]
    fn token_is_bound_to_every_field() {
        let args = json!({"agent": "A1", "command": "rm -rf /tmp/x"});
        let now = now_secs();
        let token = issue_token(&secret(), "run-1", TOOL_AGENT_EXEC, &args, "alice", now + 60)
            .expect("token");

        assert!(verify_token(&secret(), &token, "run-1", TOOL_AGENT_EXEC, &args, "alice", now));
        assert!(!verify_token(&secret(), &token, "run-2", TOOL_AGENT_EXEC, &args, "alice", now));
        assert!(!verify_token(&secret(), &token, "run-1", TOOL_AGENT_KILL, &args, "alice", now));
        assert!(!verify_token(&secret(), &token, "run-1", TOOL_AGENT_EXEC, &args, "bob", now));
        assert!(!verify_token(
            &secret(),
            &token,
            "run-1",
            TOOL_AGENT_EXEC,
            &json!({}),
            "alice",
            now
        ));
        assert!(!verify_token(
            &secret(),
            &token,
            "run-1",
            TOOL_AGENT_EXEC,
            &args,
            "alice",
            now + 61
        ));
    }
}
