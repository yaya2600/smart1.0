//! 命令风险分类：在“人工审批”之前先给出一条 exec 命令的语义与危险信号。
//!
//! 借鉴 claw-code 的 `rust/crates/runtime/src/bash_validation.rs`
//! （`classify_command` / `check_destructive` / `extract_first_command`）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 定位差异：上游是“按权限模式拦截”的校验器，本项目没有 ReadOnly/WorkspaceWrite
//! 这种会话级模式，只有 `policy::RiskLevel` 三档 + 一次性审批。所以这里不返回
//! `Block/Warn`，而是返回**事实**（意图 + 风险信号），由调用方决定：
//! - master 审批弹窗展示“这条命令要干什么、危险在哪”；
//! - 命中 `Critical` 时审批要求精确输入目标标识（与 `policy::RiskLevel::Danger` 对齐）；
//! - 后续接入只读子代理时，用 `is_plain_read_only()` 判断能否免审批。
//!
//! 有意不做的事：不做真正的 shell 语法解析。命令字符串是模型给的文本，
//! 任何“看起来解析过了”的结论都可能被引号、变量展开、`$(...)` 推翻。
//! 这里的分类只用于**提示与收紧审批**，绝不用于放行。

use std::fmt;

/// 单条风险说明的最大字符数：够看清是什么，又不会把审批弹窗撑爆。
pub const MAX_DETAIL_CHARS: usize = 200;

/// 命令的语义意图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandIntent {
    /// 只读：列目录、读文件、查进程等，不改变文件或系统状态。
    ReadOnly,
    /// 写文件：复制、移动、创建、改权限等。
    Write,
    /// 破坏性：删除、擦除、覆盖磁盘。
    Destructive,
    /// 网络：下载、上传、远程连接、扫描。
    Network,
    /// 进程管理：查看或终止进程。
    ProcessManagement,
    /// 包管理：安装、升级、卸载软件。
    PackageManagement,
    /// 系统管理：提权、挂载、服务、防火墙、用户管理。
    SystemAdmin,
    /// 无法归类：宁可当成未知，也不当成只读。
    Unknown,
}

impl CommandIntent {
    /// 稳定的协议字符串，供 CLI / master 直接展示或落盘。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Write => "write",
            Self::Destructive => "destructive",
            Self::Network => "network",
            Self::ProcessManagement => "process_management",
            Self::PackageManagement => "package_management",
            Self::SystemAdmin => "system_admin",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for CommandIntent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 风险信号严重度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskSeverity {
    /// 提示：值得在审批弹窗里写一句，但不影响审批档位。
    Notice,
    /// 警告：命令会改动或触及工作区之外的资源，审批里要突出显示。
    Warn,
    /// 严重：可能不可恢复地破坏数据，审批必须精确输入目标标识。
    Critical,
}

impl RiskSeverity {
    /// 稳定字符串，供 UI 上色与落盘。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Notice => "notice",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

/// 风险信号的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskKind {
    /// 命中已知的破坏性命令片段（如 `rm -rf /`）。
    DestructivePattern,
    /// 命令本身即破坏性工具（`shred`、`wipefs`）。
    AlwaysDestructive,
    /// 递归强制删除，但目标不明确。
    BroadRecursiveDelete,
    /// 通过重定向或管道写文件。
    WriteRedirection,
    /// 提权执行（`sudo` / `su`）。
    PrivilegeEscalation,
    /// 写命令指向系统目录。
    OutsideWorkspace,
    /// 就地编辑（`sed -i`、`find -delete`、`find -exec`）。
    InPlaceEdit,
    /// 非只读的 git 子命令。
    WriteSubcommand,
    /// 命令无法归类。
    Unclassified,
}

impl RiskKind {
    /// 稳定字符串，供 UI 分组与日志检索。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DestructivePattern => "destructive_pattern",
            Self::AlwaysDestructive => "always_destructive",
            Self::BroadRecursiveDelete => "broad_recursive_delete",
            Self::WriteRedirection => "write_redirection",
            Self::PrivilegeEscalation => "privilege_escalation",
            Self::OutsideWorkspace => "outside_workspace",
            Self::InPlaceEdit => "in_place_edit",
            Self::WriteSubcommand => "write_subcommand",
            Self::Unclassified => "unclassified",
        }
    }
}

/// 一条风险信号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskFinding {
    /// 严重度。
    pub severity: RiskSeverity,
    /// 种类。
    pub kind: RiskKind,
    /// 人话说明，长度受 [`MAX_DETAIL_CHARS`] 限制。
    pub detail: String,
}

/// 一条命令的评估结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandAssessment {
    /// 原始命令（未裁剪；展示时由调用方截断）。
    pub command: String,
    /// 提取出的首个命令名，空串表示没提取到。
    pub first_command: String,
    /// 语义意图。
    pub intent: CommandIntent,
    /// 全部风险信号，按发现顺序排列。
    pub findings: Vec<RiskFinding>,
}

impl CommandAssessment {
    /// 最高严重度；没有任何信号时为 `None`。
    #[must_use]
    pub fn highest_severity(&self) -> Option<RiskSeverity> {
        self.findings.iter().map(|finding| finding.severity).max()
    }

    /// 是否需要“精确输入目标标识”才能批准。
    ///
    /// 与 `policy::RiskLevel::Danger` 的审批要求对齐：命中严重信号即升级。
    #[must_use]
    pub fn requires_exact_target(&self) -> bool {
        self.highest_severity() == Some(RiskSeverity::Critical)
    }

    /// 是否是“没有风险信号的纯只读命令”。
    ///
    /// 注意：这只代表**看起来**只读。调用方不能因此跳过审批，
    /// 除非同时确认了工具面、shell 与目标主机环境。
    #[must_use]
    pub fn is_plain_read_only(&self) -> bool {
        self.intent == CommandIntent::ReadOnly && self.findings.is_empty()
    }
}

/// 只读命令白名单（与上游 `SEMANTIC_READ_ONLY_COMMANDS` 一致）。
const READ_ONLY_COMMANDS: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "wc",
    "sort",
    "uniq",
    "grep",
    "egrep",
    "fgrep",
    "find",
    "which",
    "whereis",
    "whatis",
    "man",
    "info",
    "file",
    "stat",
    "du",
    "df",
    "free",
    "uptime",
    "uname",
    "hostname",
    "whoami",
    "id",
    "groups",
    "env",
    "printenv",
    "echo",
    "printf",
    "date",
    "cal",
    "bc",
    "expr",
    "test",
    "true",
    "false",
    "pwd",
    "tree",
    "diff",
    "cmp",
    "md5sum",
    "sha256sum",
    "sha1sum",
    "xxd",
    "od",
    "hexdump",
    "strings",
    "readlink",
    "realpath",
    "basename",
    "dirname",
    "seq",
    "yes",
    "tput",
    "column",
    "jq",
    "yq",
    "xargs",
    "tr",
    "cut",
    "paste",
    "awk",
    "sed",
];

/// 写文件命令。
const WRITE_COMMANDS: &[&str] = &[
    "cp", "mv", "rm", "mkdir", "rmdir", "touch", "chmod", "chown", "chgrp", "ln", "install", "tee",
    "truncate", "shred", "mkfifo", "mknod", "dd",
];

/// 网络命令。
const NETWORK_COMMANDS: &[&str] = &[
    "curl",
    "wget",
    "ssh",
    "scp",
    "rsync",
    "ftp",
    "sftp",
    "nc",
    "ncat",
    "telnet",
    "ping",
    "traceroute",
    "dig",
    "nslookup",
    "host",
    "whois",
    "ifconfig",
    "ip",
    "netstat",
    "ss",
    "nmap",
];

/// 进程管理命令。
const PROCESS_COMMANDS: &[&str] = &[
    "kill", "pkill", "killall", "ps", "top", "htop", "bg", "fg", "jobs", "nohup", "disown", "wait",
    "nice", "renice",
];

/// 包管理命令。
const PACKAGE_COMMANDS: &[&str] = &[
    "apt", "apt-get", "yum", "dnf", "pacman", "brew", "pip", "pip3", "npm", "yarn", "pnpm", "bun",
    "cargo", "gem", "go", "rustup", "snap", "flatpak",
];

/// 系统管理命令。
const SYSTEM_ADMIN_COMMANDS: &[&str] = &[
    "sudo",
    "su",
    "chroot",
    "mount",
    "umount",
    "fdisk",
    "parted",
    "lsblk",
    "blkid",
    "systemctl",
    "service",
    "journalctl",
    "dmesg",
    "modprobe",
    "insmod",
    "rmmod",
    "iptables",
    "ufw",
    "firewall-cmd",
    "sysctl",
    "crontab",
    "at",
    "useradd",
    "userdel",
    "usermod",
    "groupadd",
    "groupdel",
    "passwd",
    "visudo",
];

/// 自身即破坏性的命令：不论参数都要人看清楚。
const ALWAYS_DESTRUCTIVE_COMMANDS: &[&str] = &["shred", "wipefs"];

/// 只读的 git 子命令（与上游一致）。
const GIT_READ_ONLY_SUBCOMMANDS: &[&str] = &[
    "status",
    "log",
    "diff",
    "show",
    "branch",
    "tag",
    "stash",
    "remote",
    "fetch",
    "ls-files",
    "ls-tree",
    "cat-file",
    "rev-parse",
    "describe",
    "shortlog",
    "blame",
    "bisect",
    "reflog",
    "config",
];

/// 已知破坏性片段与说明。匹配方式是小写包含，因此大小写变体同样命中。
const DESTRUCTIVE_PATTERNS: &[(&str, &str)] = &[
    ("rm -rf ~", "递归强制删除家目录"),
    ("rm -rf *", "递归强制删除当前目录全部文件"),
    ("rm -rf .", "递归强制删除当前目录"),
    ("mkfs", "创建文件系统会摧毁设备上的原有数据"),
    ("dd if=", "直接写磁盘，可能覆盖分区或设备"),
    ("> /dev/sd", "向裸磁盘设备写入"),
    ("chmod -r 777", "递归设置全局可写权限"),
    ("chmod -r 000", "递归清除全部权限"),
    (":(){ :|:& };:", "fork 炸弹，会拖垮系统"),
];

/// 写重定向操作符。
const WRITE_REDIRECTIONS: &[&str] = &[">>", ">"];

/// sudo/doas 中带值的选项：跳过选项时要把它们的值一起跳过。
const SUDO_OPTIONS_WITH_VALUE: &[&str] = &[
    "-u",
    "-g",
    "-p",
    "-C",
    "-h",
    "-r",
    "-t",
    "-U",
    "--user",
    "--group",
    "--prompt",
    "--close-from",
    "--host",
    "--role",
    "--type",
    "--other-user",
];

/// git 中带值的全局选项。
const GIT_OPTIONS_WITH_VALUE: &[&str] =
    &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--exec-path"];

/// 写命令会触及的系统目录前缀。
const SYSTEM_PATH_PREFIXES: &[&str] =
    &["/etc/", "/usr/", "/var/", "/boot/", "/sys/", "/proc/", "/dev/", "/sbin/", "/lib/", "/opt/"];

/// 判断一个词是否是“合法的环境变量名”（跳过 `KEY=value cmd` 前缀用）。
fn is_env_assignment(word: &str) -> bool {
    let Some(equals) = word.find('=') else {
        return false;
    };
    let name = &word[..equals];
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        // 纯数字开头的不是合法变量名，避免把 `2>/dev/null` 误判。
        && !name.starts_with(|character: char| character.is_ascii_digit())
}

/// 把命令按 `;`、`&&`、`||`、`|`、换行切成段。
///
/// 只做粗切分：引号里的分隔符没被保护，所以切分结果只能用于**提示**。
fn segments(command: &str) -> Vec<&str> {
    command
        .split([';', '\n', '&', '|'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// 提取首个命令名：跳过环境变量前缀与 `sudo` 的选项。
///
/// 与上游 `extract_first_command` 的差异：上游遇到 `a | b` 只取 `a`，
/// 这里先按分隔符切段再取第一段的第一个词，得到同样的结果，
/// 但后续可以逐段检查（见 [`assess`] 的管道写入检测）。
#[must_use]
pub fn first_command(command: &str) -> String {
    let parts = segments(command);
    let Some(first_segment) = parts.first() else {
        return String::new();
    };
    let mut words = first_segment.split_whitespace();
    while let Some(word) = words.next() {
        if is_env_assignment(word) {
            continue;
        }
        // `sudo -u root cmd`：跳过 sudo 与其选项，定位真正的命令。
        if word == "sudo" || word == "doas" {
            return next_positional(&mut words, SUDO_OPTIONS_WITH_VALUE)
                .map_or_else(String::new, ToString::to_string);
        }
        return word.to_string();
    }
    String::new()
}

/// 取下一个“位置参数”，跳过选项及其值。
///
/// 上游的写法是 `find(|p| !p.starts_with('-'))`，会把 `sudo -u root cmd`
/// 里的 `root`（`-u` 的值）当成命令。这里显式处理带值选项。
fn next_positional<'a>(
    words: &mut std::str::SplitWhitespace<'a>,
    options_with_value: &[&str],
) -> Option<&'a str> {
    loop {
        let candidate = words.next()?;
        if !candidate.starts_with('-') {
            return Some(candidate);
        }
        // `--user=root` 这种写法自带值；`-u root` 的值是下一个词。
        if options_with_value.contains(&candidate) {
            let _ = words.next();
        }
    }
}

/// 取 git 子命令（跳过 `-C /path` 这类选项）。
fn git_subcommand(segment: &str) -> Option<String> {
    let mut words = segment.split_whitespace();
    // 第一个词是 `git` 本身。
    let _ = words.next();
    // `git -C /repo log`：`-C` 带值，必须连值跳过，否则会把 `/repo` 当子命令。
    next_positional(&mut words, GIT_OPTIONS_WITH_VALUE).map(ToString::to_string)
}

/// 判断命令是否是只读。
fn classify(command: &str, first: &str) -> CommandIntent {
    if READ_ONLY_COMMANDS.contains(&first) {
        // 上游把 `sed`、`find`、`xargs` 整体算只读，但它们的写用法很常见：
        // - `sed -i` 就地改写文件；
        // - `find -delete` / `find -exec rm ...` 删除或执行命令；
        // - `xargs` 后面的命令无法静态确定。
        // 这几条在本项目里按写/未知处理，宁可多要一次审批。
        let lowered = command.to_ascii_lowercase();
        if first == "sed" && lowered.contains(" -i") {
            return CommandIntent::Write;
        }
        if first == "find" && (lowered.contains(" -delete") || lowered.contains(" -exec")) {
            return CommandIntent::Write;
        }
        if first == "xargs" {
            return CommandIntent::Unknown;
        }
        return CommandIntent::ReadOnly;
    }

    if ALWAYS_DESTRUCTIVE_COMMANDS.contains(&first) || first == "rm" {
        return CommandIntent::Destructive;
    }
    if WRITE_COMMANDS.contains(&first) {
        return CommandIntent::Write;
    }
    if NETWORK_COMMANDS.contains(&first) {
        return CommandIntent::Network;
    }
    if PROCESS_COMMANDS.contains(&first) {
        return CommandIntent::ProcessManagement;
    }
    if PACKAGE_COMMANDS.contains(&first) {
        return CommandIntent::PackageManagement;
    }
    if SYSTEM_ADMIN_COMMANDS.contains(&first) {
        return CommandIntent::SystemAdmin;
    }
    if first == "git" {
        return match git_subcommand(command) {
            Some(subcommand) if GIT_READ_ONLY_SUBCOMMANDS.contains(&subcommand.as_str()) => {
                CommandIntent::ReadOnly
            }
            // 裸 `git` 与未知子命令都按写处理：未知不等于安全。
            _ => CommandIntent::Write,
        };
    }
    CommandIntent::Unknown
}

/// 截断说明文本，按字符而不是字节，避免切断多字节字符。
fn truncate_detail(text: &str) -> String {
    if text.chars().count() <= MAX_DETAIL_CHARS {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(MAX_DETAIL_CHARS).collect();
    truncated.push('…');
    truncated
}

/// 收集一条命令的全部风险信号。
fn collect_findings(command: &str, first: &str, intent: CommandIntent) -> Vec<RiskFinding> {
    let mut findings = Vec::new();
    let lowered = command.to_ascii_lowercase();

    // 根目录删除单独判定：用子串匹配 `rm -rf /` 会把 `rm -rf /var/tmp/x`
    // 也判成“删根”，导致审批档位被无谓拉满。
    if deletes_root(command) {
        findings.push(RiskFinding {
            severity: RiskSeverity::Critical,
            kind: RiskKind::DestructivePattern,
            detail: "递归强制删除根目录，会摧毁系统".to_string(),
        });
    }

    for &(pattern, reason) in DESTRUCTIVE_PATTERNS {
        // 注意：`chmod -R 777` 在表里是全小写，比较前统一转小写。
        if lowered.contains(pattern) {
            findings.push(RiskFinding {
                severity: RiskSeverity::Critical,
                kind: RiskKind::DestructivePattern,
                detail: truncate_detail(&format!("命中 `{pattern}`：{reason}")),
            });
        }
    }

    if ALWAYS_DESTRUCTIVE_COMMANDS.contains(&first) {
        findings.push(RiskFinding {
            severity: RiskSeverity::Critical,
            kind: RiskKind::AlwaysDestructive,
            detail: truncate_detail(&format!("`{first}` 本身就会造成数据丢失")),
        });
    }

    // `rm -rf` 的通用形态：命中上面的具体目标时已经记过严重信号，
    // 这里再补一条“目标需核对”的警告，避免重复升级档位。
    if first == "rm" && has_recursive_force_flags(&lowered) {
        let already_critical =
            findings.iter().any(|finding| finding.severity == RiskSeverity::Critical);
        if !already_critical {
            findings.push(RiskFinding {
                severity: RiskSeverity::Warn,
                kind: RiskKind::BroadRecursiveDelete,
                detail: "递归强制删除：批准前确认目标路径".to_string(),
            });
        }
    }

    // 管道后段或重定向把内容写出去。
    if WRITE_REDIRECTIONS.iter().any(|operator| command.contains(operator)) {
        findings.push(RiskFinding {
            severity: RiskSeverity::Warn,
            kind: RiskKind::WriteRedirection,
            detail: "命令包含输出重定向，会写文件".to_string(),
        });
    }
    let piped_write = segments(command)
        .iter()
        .skip(1)
        .any(|segment| WRITE_COMMANDS.contains(&first_command(segment).as_str()));
    if piped_write {
        findings.push(RiskFinding {
            severity: RiskSeverity::Warn,
            kind: RiskKind::WriteRedirection,
            detail: "管道后段是写命令，会把数据写出去".to_string(),
        });
    }

    // 提权。
    if lowered.contains("sudo ") || lowered.starts_with("sudo") || first == "su" {
        findings.push(RiskFinding {
            severity: RiskSeverity::Notice,
            kind: RiskKind::PrivilegeEscalation,
            detail: "命令以提权方式执行".to_string(),
        });
    }

    // 写命令指向系统目录。
    let writes = matches!(intent, CommandIntent::Write | CommandIntent::Destructive);
    if writes && SYSTEM_PATH_PREFIXES.iter().any(|prefix| command.contains(prefix)) {
        findings.push(RiskFinding {
            severity: RiskSeverity::Warn,
            kind: RiskKind::OutsideWorkspace,
            detail: "写命令指向系统目录，超出工作区范围".to_string(),
        });
    }

    // 就地编辑。
    if (first == "sed" && lowered.contains(" -i"))
        || (first == "find" && (lowered.contains(" -delete") || lowered.contains(" -exec")))
    {
        findings.push(RiskFinding {
            severity: RiskSeverity::Warn,
            kind: RiskKind::InPlaceEdit,
            detail: "命令会就地修改或删除文件".to_string(),
        });
    }

    // 非只读 git 子命令。
    if first == "git" {
        match git_subcommand(command) {
            Some(subcommand) if GIT_READ_ONLY_SUBCOMMANDS.contains(&subcommand.as_str()) => {}
            Some(subcommand) => findings.push(RiskFinding {
                severity: RiskSeverity::Notice,
                kind: RiskKind::WriteSubcommand,
                detail: truncate_detail(&format!("git {subcommand} 会改动仓库状态")),
            }),
            None => {}
        }
    }

    if intent == CommandIntent::Unknown {
        findings.push(RiskFinding {
            severity: RiskSeverity::Notice,
            kind: RiskKind::Unclassified,
            detail: "命令无法归类，按未知风险处理".to_string(),
        });
    }

    findings
}

/// 判断命令是否在删根目录。
///
/// 判定条件同时成立：首命令是 `rm`、带递归与强制标记、目标是 `/` 或
/// 显式 `--no-preserve-root`。这样 `rm -rf /var/tmp/x` 不会被误判。
fn deletes_root(command: &str) -> bool {
    let first = first_command(command);
    if first != "rm" {
        return false;
    }
    if !has_recursive_force_flags(&command.to_ascii_lowercase()) {
        return false;
    }
    command
        .split_whitespace()
        .any(|word| word == "/" || word == "/*" || word == "--no-preserve-root")
}

/// 判断 `rm` 是否带递归且强制。
///
/// 同时接受 `-rf`、`-fr`、`-r -f` 三种写法，避免只认一种而漏判。
fn has_recursive_force_flags(lowered_command: &str) -> bool {
    let mut recursive = false;
    let mut force = false;
    for word in lowered_command.split_whitespace() {
        if !word.starts_with('-') {
            continue;
        }
        // 长选项：`--recursive` / `--force`。
        if word == "--recursive" {
            recursive = true;
        }
        if word == "--force" {
            force = true;
        }
        // 短选项簇：`-rf`、`-Rf`、`-f`、`-r`。
        for letter in word.trim_start_matches('-').chars() {
            match letter {
                'r' => recursive = true,
                'f' => force = true,
                _ => {}
            }
        }
    }
    recursive && force
}

/// 评估一条命令。
///
/// 返回值是**事实集合**，不是放行结论；调用方仍必须走审批。
#[must_use]
pub fn assess(command: &str) -> CommandAssessment {
    let first = first_command(command);
    let intent = classify(command, &first);
    let findings = collect_findings(command, &first, intent);
    CommandAssessment { command: command.to_string(), first_command: first, intent, findings }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_command_skips_environment_prefix() {
        assert_eq!(first_command("FOO=1 BAR=2 ls -la"), "ls");
    }

    #[test]
    fn first_command_skips_sudo_options() {
        assert_eq!(first_command("sudo -u root systemctl restart nginx"), "systemctl");
        assert_eq!(first_command("sudo rm -rf /tmp/x"), "rm");
    }

    #[test]
    fn first_command_returns_empty_for_blank_input() {
        assert_eq!(first_command(""), "");
        assert_eq!(first_command("   \n  "), "");
    }

    #[test]
    fn numeric_redirection_is_not_mistaken_for_env_prefix() {
        // `2>/dev/null` 不是变量赋值，不能被跳过成空命令。
        assert_eq!(first_command("cat /etc/hosts 2>/dev/null"), "cat");
    }

    #[test]
    fn read_only_commands_are_classified_as_read_only() {
        for command in ["ls -la", "cat /etc/hosts", "grep -r needle .", "ps aux"] {
            let first = first_command(command);
            let expected = if first == "ps" {
                // ps 属于进程管理，但不是只读白名单外的危险动作。
                CommandIntent::ProcessManagement
            } else {
                CommandIntent::ReadOnly
            };
            assert_eq!(classify(command, &first), expected, "{command}");
        }
    }

    #[test]
    fn sed_in_place_is_a_write_even_though_sed_is_read_only() {
        let first = first_command("sed -i 's/a/b/' app.conf");
        assert_eq!(first, "sed");
        assert_eq!(classify("sed -i 's/a/b/' app.conf", &first), CommandIntent::Write);
        assert!(
            assess("sed -i 's/a/b/' app.conf")
                .findings
                .iter()
                .any(|finding| finding.kind == RiskKind::InPlaceEdit)
        );
    }

    #[test]
    fn find_delete_and_exec_are_writes() {
        for command in ["find . -name '*.log' -delete", "find . -exec rm {} ;"] {
            let first = first_command(command);
            assert_eq!(classify(command, &first), CommandIntent::Write, "{command}");
        }
    }

    #[test]
    fn plain_find_stays_read_only() {
        let command = "find . -name '*.rs'";
        assert_eq!(classify(command, &first_command(command)), CommandIntent::ReadOnly);
    }

    #[test]
    fn xargs_is_unknown_because_its_target_cannot_be_static() {
        let command = "xargs rm";
        let assessment = assess(command);
        assert_eq!(assessment.intent, CommandIntent::Unknown);
        assert!(assessment.findings.iter().any(|finding| finding.kind == RiskKind::Unclassified));
    }

    #[test]
    fn rm_and_shred_are_destructive() {
        assert_eq!(assess("rm notes.txt").intent, CommandIntent::Destructive);
        assert_eq!(assess("shred -u secret.bin").intent, CommandIntent::Destructive);
        assert!(assess("shred -u secret.bin").requires_exact_target());
    }

    #[test]
    fn git_read_only_subcommands_are_recognized() {
        for command in ["git status", "git -C /repo log --oneline", "git diff HEAD~1"] {
            assert_eq!(
                classify(command, &first_command(command)),
                CommandIntent::ReadOnly,
                "{command}"
            );
        }
    }

    #[test]
    fn git_write_subcommands_are_flagged() {
        let assessment = assess("git push origin main");
        assert_eq!(assessment.intent, CommandIntent::Write);
        assert!(
            assessment.findings.iter().any(|finding| finding.kind == RiskKind::WriteSubcommand)
        );
    }

    #[test]
    fn bare_git_is_conservatively_a_write() {
        assert_eq!(classify("git", &first_command("git")), CommandIntent::Write);
    }

    #[test]
    fn root_recursive_delete_is_critical_and_requires_exact_target() {
        let assessment = assess("rm -rf / --no-preserve-root");
        assert_eq!(assessment.highest_severity(), Some(RiskSeverity::Critical));
        assert!(assessment.requires_exact_target());
        // 命中具体目标后不再重复加“目标需核对”的警告。
        assert!(
            !assessment
                .findings
                .iter()
                .any(|finding| finding.kind == RiskKind::BroadRecursiveDelete)
        );
    }

    #[test]
    fn broad_recursive_delete_warns_without_escalating_to_critical() {
        let assessment = assess("rm -rf /var/tmp/build");
        assert_eq!(assessment.highest_severity(), Some(RiskSeverity::Warn));
        assert!(!assessment.requires_exact_target());
        assert!(
            assessment
                .findings
                .iter()
                .any(|finding| finding.kind == RiskKind::BroadRecursiveDelete)
        );
        // 同一时间也命中“写系统目录”。
        assert!(
            assessment.findings.iter().any(|finding| finding.kind == RiskKind::OutsideWorkspace)
        );
    }

    #[test]
    fn recursive_force_flags_are_detected_in_every_spelling() {
        for command in ["rm -rf x", "rm -fr x", "rm -r -f x", "rm --recursive --force x"] {
            assert!(has_recursive_force_flags(command), "{command}");
        }
        for command in ["rm -r x", "rm -f x", "rm --recursive x"] {
            assert!(!has_recursive_force_flags(command), "{command}");
        }
    }

    #[test]
    fn output_redirection_is_flagged_as_write() {
        let assessment = assess("echo hello > /tmp/out.txt");
        assert!(
            assessment.findings.iter().any(|finding| finding.kind == RiskKind::WriteRedirection)
        );
    }

    #[test]
    fn piping_into_a_write_command_is_flagged() {
        let assessment = assess("cat dump.sql | tee /var/tmp/dump.sql");
        assert!(
            assessment.findings.iter().any(|finding| finding.kind == RiskKind::WriteRedirection)
        );
    }

    #[test]
    fn privilege_escalation_is_only_a_notice() {
        let assessment = assess("sudo -u root id");
        let finding = assessment
            .findings
            .iter()
            .find(|finding| finding.kind == RiskKind::PrivilegeEscalation)
            .expect("应当命中提权提示");
        assert_eq!(finding.severity, RiskSeverity::Notice);
    }

    #[test]
    fn plain_read_only_command_has_no_findings() {
        let assessment = assess("ls -la /tmp");
        assert!(assessment.is_plain_read_only());
        assert_eq!(assessment.highest_severity(), None);
    }

    #[test]
    fn unknown_command_is_not_treated_as_safe() {
        let assessment = assess("./deploy.sh --all");
        assert_eq!(assessment.intent, CommandIntent::Unknown);
        assert!(!assessment.is_plain_read_only());
    }

    #[test]
    fn detail_text_is_truncated_by_characters() {
        let long = "a".repeat(MAX_DETAIL_CHARS + 50);
        let truncated = truncate_detail(&long);
        assert_eq!(truncated.chars().count(), MAX_DETAIL_CHARS + 1);
        // 多字节字符不能被切成半个。
        let chinese = "删".repeat(MAX_DETAIL_CHARS + 5);
        let truncated = truncate_detail(&chinese);
        assert_eq!(truncated.chars().count(), MAX_DETAIL_CHARS + 1);
    }

    #[test]
    fn intent_and_severity_strings_are_stable() {
        assert_eq!(CommandIntent::ReadOnly.as_str(), "read_only");
        assert_eq!(CommandIntent::PackageManagement.as_str(), "package_management");
        assert_eq!(RiskSeverity::Critical.as_str(), "critical");
        assert_eq!(RiskKind::BroadRecursiveDelete.as_str(), "broad_recursive_delete");
        assert_eq!(CommandIntent::Unknown.to_string(), "unknown");
    }

    #[test]
    fn severity_ordering_matches_escalation() {
        assert!(RiskSeverity::Critical > RiskSeverity::Warn);
        assert!(RiskSeverity::Warn > RiskSeverity::Notice);
    }
}
