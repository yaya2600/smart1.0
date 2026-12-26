//! 凭据脱敏：文本进入模型提示词 / 日志 / 工具回执之前，把密码、token、私钥换成固定 `***`。
//!
//! 为什么这样实现：
//! 1. 纯函数：不写库、不写文件、不打日志，任意线程可直接调用，副作用面为零。
//! 2. 固定 3 字符占位：不保留原长度，避免用长度反推原凭据。
//! 3. 零新增依赖：`core` 的 `[dependencies]` 里没有 `regex` 直依赖（只有传递依赖），
//!    而本工位只允许改这一个文件，所以用 std 手写扫描器；规则表是函数指针常量，
//!    不存在「每次调用重新编译正则」的开销。
//! 4. 只盖凭据本身：头名、方案名、键名、命令前缀、连接串里的 user/host 全部原样保留；
//!    其余内容（含换行、缩进、中文）一字不动，比整行丢弃更利于排障。
//! 5. 幂等：占位 `***` 再次进入任一规则时，要么不匹配，要么原位换回 `***`，
//!    因此 `redact(&redact(x)) == redact(x)`。

/// 遮盖后的占位文本；固定 3 字符，避免通过比较长度反推原值。
pub const REDACT_PLACEHOLDER: &str = "***";

/// 依次施行的脱敏规则。顺序即执行顺序：
/// 先整块（PEM）→ 整体结构（JWT / 连接串 / 头）→ 命令行 → 单个 token，
/// 避免长凭据先被短规则切成碎片、再也拼不回去。
const RULES: [fn(&str) -> String; 15] = [
    rule_pem_private_key,
    rule_jwt,
    rule_url_password,
    rule_auth_header,
    rule_sshpass_password,
    rule_password_long_option,
    rule_mysql_password,
    rule_password_key_value,
    rule_api_key_value,
    rule_net_use_password,
    rule_cmdkey_password,
    rule_aws_access_key,
    rule_github_token,
    rule_sk_style_key,
    rule_slack_token,
];

// ---- 字面量：数字都带语义，改动前先对照官方格式 ----

/// AWS 访问密钥前缀：`AKIA` 是长期密钥，`ASIA` 是 STS 临时密钥。
const AWS_KEY_PREFIXES: [&str; 2] = ["AKIA", "ASIA"];

/// AWS 密钥正文长度：前缀之后固定 16 位大写字母或数字。
const AWS_KEY_BODY_LEN: usize = 16;

/// GitHub 经典 token 前缀。
const GITHUB_TOKEN_PREFIXES: [&str; 5] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"];

/// GitHub 经典 token 正文最少长度：官方为 36 位，多出来的继续一起吃掉。
const GITHUB_TOKEN_BODY_MIN: usize = 36;

/// GitHub fine-grained token 前缀。
const GITHUB_FINE_PREFIX: &str = "github_pat_";

/// fine-grained token 正文最少长度：真实值远长于此，取 22 只为压掉误报。
const GITHUB_FINE_BODY_MIN: usize = 22;

/// OpenAI 风格 key 前缀（`sk-proj-` / `sk-ant-` 都落在这个前缀后面）。
const SK_STYLE_PREFIX: &str = "sk-";

/// `sk-` 之后的正文最少长度：20 位足以排除 `sk-learn` 这类普通单词。
const SK_STYLE_BODY_MIN: usize = 20;

/// Slack token 前缀。
const SLACK_PREFIX: &str = "xox";

/// Slack token 的类别字母（bot / app / user / refresh / ...）。
const SLACK_KINDS: [u8; 5] = *b"baprs";

/// Slack token 正文最少长度：真实 token 含时间戳与随机串，远长于此。
const SLACK_BODY_MIN: usize = 10;

/// 连接串 scheme，按「更长优先」排列，避免 `mongodb+srv` 被 `mongodb` 抢走。
const URL_SCHEMES: [&str; 9] = [
    "postgresql",
    "mongodb+srv",
    "postgres",
    "mongodb",
    "rediss",
    "redis",
    "amqps",
    "amqp",
    "mysql",
];

/// 需要脱敏的 Authorization 头名，长的排前面。
const AUTH_HEADERS: [&str; 2] = ["proxy-authorization", "authorization"];

/// Authorization 头里需要保留的方案名。
const AUTH_SCHEMES: [&str; 3] = ["bearer", "basic", "token"];

/// 键值形态里视为「密码键」的名字，长的排前面，避免 `pwd` 抢 `passwd`。
const PASSWORD_KEYS: [&str; 3] = ["password", "passwd", "pwd"];

/// API key 的键名形态，长的排前面，避免 `api-key` 抢 `x-api-key`。
const API_KEY_NAMES: [&str; 4] = ["x-api-key", "api-key", "api_key", "apikey"];

// ---- 通用扫描器 ----

/// 单趟重写：在字节位置 `i` 上询问匹配器，命中就把 `[i, end)` 换成替换文本，
/// 否则原样抄一个字符（按 `char` 前进，保证切片永远落在字符边界）。
fn rewrite_with<F>(input: &str, mut matcher: F) -> String
where
    F: FnMut(&str, usize) -> Option<(usize, String)>,
{
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        match matcher(input, i) {
            Some((end, replacement)) if end > i => {
                out.push_str(&replacement);
                i = end;
            }
            _ => {
                let ch = input[i..].chars().next().expect("i 必然落在字符边界上");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// 是否为 ASCII 单词字符（与正则 `\b` 的字符集一致：字母、数字、下划线）。
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// 是否为 ASCII 空白；非 ASCII 字符按「非空白」处理，宁可少切也不误切中文。
fn is_space(b: u8) -> bool {
    b.is_ascii_whitespace()
}

/// 前一个字节是不是单词字符：用于 `\b` 式左边界。
fn prev_is_word(input: &str, i: usize) -> bool {
    i > 0 && is_word_byte(input.as_bytes()[i - 1])
}

/// 前一个字节是不是字母数字：键名允许 `db_password` 这种下划线前缀，所以不排除 `_`。
fn prev_is_alnum(input: &str, i: usize) -> bool {
    i > 0 && input.as_bytes()[i - 1].is_ascii_alphanumeric()
}

/// 大小写不敏感地判断 `hay[at..]` 是否以 `needle` 开头。
fn starts_with_ci(hay: &str, at: usize, needle: &str) -> bool {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    at + n.len() <= h.len() && h[at..at + n.len()].eq_ignore_ascii_case(n)
}

/// 从 `from` 起找 `needle`，大小写不敏感。
fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || from >= h.len() {
        return None;
    }
    let mut i = from;
    while i + n.len() <= h.len() {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 从 `start` 起按谓词吃一段连续字节，返回结束下标（不含）。
fn run_end(bytes: &[u8], start: usize, pred: impl Fn(u8) -> bool) -> usize {
    let mut i = start;
    while i < bytes.len() && pred(bytes[i]) {
        i += 1;
    }
    i
}

/// 当前行的结束下标（`\n` / `\r` 或文末）。
fn line_end(input: &str, from: usize) -> usize {
    let b = input.as_bytes();
    let mut i = from;
    while i < b.len() && b[i] != b'\n' && b[i] != b'\r' {
        i += 1;
    }
    i
}

/// 读取一个「值」：引号包裹就读到配对引号（含引号，不跨行），否则读到空白或 `delims`。
/// 返回结束下标（不含）。空值返回 `None`，避免把 `password=` 这种空键值也改写。
fn read_value(input: &str, start: usize, delims: &[u8]) -> Option<usize> {
    let b = input.as_bytes();
    if start >= b.len() {
        return None;
    }
    let first = b[start];
    if first == b'"' || first == b'\'' {
        let mut i = start + 1;
        while i < b.len() {
            if b[i] == first {
                return Some(i + 1);
            }
            if b[i] == b'\n' || b[i] == b'\r' {
                return Some(i);
            }
            i += 1;
        }
        return Some(b.len());
    }
    let mut i = start;
    while i < b.len() {
        let c = b[i];
        if is_space(c) || delims.contains(&c) {
            break;
        }
        i += 1;
    }
    if i == start { None } else { Some(i) }
}

/// 把 `[start, end)` 换成 `***`，并保留 `[keep_from, start)` 的原样前缀。
fn replace_span(input: &str, keep_from: usize, start: usize, end: usize) -> (usize, String) {
    let mut out = String::with_capacity(start - keep_from + REDACT_PLACEHOLDER.len());
    out.push_str(&input[keep_from..start]);
    out.push_str(REDACT_PLACEHOLDER);
    (end, out)
}

// ---- 1. PEM 私钥整块 ----

/// `-----BEGIN ... PRIVATE KEY-----` 到配对的 `END`：整块（可跨行）换成 `***`。
/// 块外文本原样保留；没有配对的 END 就不动，避免把半截文件吞掉。
fn rule_pem_private_key(input: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    const DASHES: &str = "-----";
    const MARK: &str = "PRIVATE KEY";

    rewrite_with(input, |s, i| {
        if !s[i..].starts_with(BEGIN) {
            return None;
        }
        let body = i + BEGIN.len();
        let head_close = s[body..].find(DASHES)? + body;
        if !s[body..head_close].contains(MARK) {
            return None;
        }
        let after_head = head_close + DASHES.len();
        let end_at = s[after_head..].find(END)? + after_head;
        let end_body = end_at + END.len();
        let end_close = s[end_body..].find(DASHES)? + end_body;
        if !s[end_body..end_close].contains(MARK) {
            return None;
        }
        Some((end_close + DASHES.len(), REDACT_PLACEHOLDER.to_owned()))
    })
}

// ---- 2. JWT ----

/// `eyJ` 开头的三段式 `header.payload.signature`：整段换成 `***`。
/// 签名段允许为空（`alg=none`），与 JWT 规范一致。
fn rule_jwt(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_word(s, i) || !s[i..].starts_with("eyJ") {
            return None;
        }
        let b = s.as_bytes();
        let is_seg = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
        let first = run_end(b, i + 3, is_seg);
        if first >= b.len() || b[first] != b'.' {
            return None;
        }
        let second_start = first + 1;
        let second = run_end(b, second_start, is_seg);
        if second == second_start || second >= b.len() || b[second] != b'.' {
            return None;
        }
        let third = run_end(b, second + 1, is_seg);
        Some((third, REDACT_PLACEHOLDER.to_owned()))
    })
}

// ---- 3. 连接串 `scheme://user:pass@host` ----

/// 只盖 `user:pass@` 里的 pass；user 段允许为空（`redis://:pw@host`）。
/// 只认常见 scheme，避免把任意 `foo://` 都当凭据。
fn rule_url_password(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_word(s, i) {
            return None;
        }
        let scheme = *URL_SCHEMES.iter().find(|sc| starts_with_ci(s, i, sc))?;
        let b = s.as_bytes();
        let mut p = i + scheme.len();
        if !s[p..].starts_with("://") {
            return None;
        }
        p += 3;
        while p < b.len() && b[p] != b':' && b[p] != b'@' && b[p] != b'/' && !is_space(b[p]) {
            p += 1;
        }
        if p >= b.len() || b[p] != b':' {
            return None;
        }
        p += 1;
        let pass_start = p;
        while p < b.len() && b[p] != b'@' && b[p] != b'/' && !is_space(b[p]) {
            p += 1;
        }
        if p == pass_start || p >= b.len() || b[p] != b'@' {
            return None;
        }
        let mut out = String::with_capacity(p - i + REDACT_PLACEHOLDER.len());
        out.push_str(&s[i..pass_start]);
        out.push_str(REDACT_PLACEHOLDER);
        out.push('@');
        Some((p + 1, out))
    })
}

// ---- 4. Authorization 头 ----

/// `Authorization: Bearer <token>` / `Basic <base64>`：保留头名与方案名，只盖凭据。
/// 头名大小写原样保留（直接抄输入切片），不做规范化。
fn rule_auth_header(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) {
            return None;
        }
        let name = *AUTH_HEADERS.iter().find(|h| starts_with_ci(s, i, h))?;
        let b = s.as_bytes();
        let mut p = i + name.len();
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        if p >= b.len() || b[p] != b':' {
            return None;
        }
        p += 1;
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        let scheme = *AUTH_SCHEMES.iter().find(|sc| starts_with_ci(s, p, sc))?;
        p += scheme.len();
        let mut saw_space = false;
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
            saw_space = true;
        }
        if !saw_space {
            return None;
        }
        let end = read_value(s, p, b",;")?;
        Some(replace_span(s, i, p, end))
    })
}

// ---- 5. sshpass -p ----

/// `sshpass -p <pw>` / `-p<pw>`：只取一行里的第一个 `-p`（sshpass 只看第一个），
/// 保留从 `sshpass` 到 `-p` 的全部前缀，只盖密码。
fn rule_sshpass_password(input: &str) -> String {
    const WORD: &str = "sshpass";

    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) || !starts_with_ci(s, i, WORD) {
            return None;
        }
        let b = s.as_bytes();
        let after = i + WORD.len();
        if after < b.len() && is_word_byte(b[after]) {
            return None;
        }
        let end_line = line_end(s, after);
        let mut p = after;
        while p + 2 < end_line {
            if is_space(b[p]) && b[p + 1] == b'-' && b[p + 2] == b'p' {
                let mut v = p + 3;
                while v < end_line && (b[v] == b' ' || b[v] == b'\t') {
                    v += 1;
                }
                if let Some(end) = read_value(s, v, b"&;|") {
                    return Some(replace_span(s, i, v, end));
                }
            }
            p += 1;
        }
        None
    })
}

// ---- 6a. `--password <v>` ----

/// 长选项与值之间是空格，键值规则要求 `=` / `:`，所以单独一条。
fn rule_password_long_option(input: &str) -> String {
    const FLAG: &str = "--password";

    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) || !starts_with_ci(s, i, FLAG) {
            return None;
        }
        let b = s.as_bytes();
        let after = i + FLAG.len();
        if after >= b.len() || !is_space(b[after]) {
            return None;
        }
        let mut v = after;
        while v < b.len() && (b[v] == b' ' || b[v] == b'\t') {
            v += 1;
        }
        let end = read_value(s, v, b"&;|")?;
        Some(replace_span(s, i, v, end))
    })
}

// ---- 6b. mysql `-p` / `-P` ----

/// 前缀必须出现 `mysql`，避免误伤 `grep -p`；一行里的每个 `-p` / `-P` 都盖。
/// 注意：mysql 的 `-P` 实际是端口，按工单要求一并遮盖（宁可多盖，不漏凭据）。
fn rule_mysql_password(input: &str) -> String {
    const WORD: &str = "mysql";

    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) || !starts_with_ci(s, i, WORD) {
            return None;
        }
        let b = s.as_bytes();
        let after = i + WORD.len();
        if after < b.len() && is_word_byte(b[after]) {
            return None;
        }
        let end_line = line_end(s, after);
        let mut out = String::new();
        let mut copied = i;
        let mut p = after;
        let mut hit = false;
        while p + 2 < end_line {
            let is_flag =
                is_space(b[p]) && b[p + 1] == b'-' && (b[p + 2] == b'p' || b[p + 2] == b'P');
            if is_flag {
                let mut v = p + 3;
                while v < end_line && (b[v] == b' ' || b[v] == b'\t') {
                    v += 1;
                }
                if let Some(end) = read_value(s, v, b"&;|") {
                    out.push_str(&s[copied..v]);
                    out.push_str(REDACT_PLACEHOLDER);
                    copied = end;
                    p = end;
                    hit = true;
                    continue;
                }
            }
            p += 1;
        }
        if !hit {
            return None;
        }
        out.push_str(&s[copied..end_line]);
        Some((end_line, out))
    })
}

// ---- 6c. `password=` / `passwd=` / `pwd=` ----

/// 键名 + `=` / `:` + 值；保留键名与原分隔符（含空格），只盖值。
/// 左边界只排除字母数字，所以 `DB_PASSWORD = x` 也能命中。
fn rule_password_key_value(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) {
            return None;
        }
        let key = *PASSWORD_KEYS.iter().find(|k| starts_with_ci(s, i, k))?;
        let b = s.as_bytes();
        let mut p = i + key.len();
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        if p >= b.len() || (b[p] != b'=' && b[p] != b':') {
            return None;
        }
        p += 1;
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        let end = read_value(s, p, b"&;,")?;
        Some(replace_span(s, i, p, end))
    })
}

// ---- 7. 通用 API key ----

/// `api_key=` / `apikey=` / `api-key:` / `X-Api-Key:`：保留键名与分隔符，只盖值。
fn rule_api_key_value(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) {
            return None;
        }
        let name = *API_KEY_NAMES.iter().find(|n| starts_with_ci(s, i, n))?;
        let b = s.as_bytes();
        let mut p = i + name.len();
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        if p >= b.len() || (b[p] != b'=' && b[p] != b':') {
            return None;
        }
        p += 1;
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        let end = read_value(s, p, b"&;,")?;
        Some(replace_span(s, i, p, end))
    })
}

// ---- 8. Windows `net use` ----

/// `net use` 的两种密码位：`net use \\srv\share <pw> /user:DOM\u` 与
/// `net use \\srv\share /user:DOM\u <pw>`。密码是与 `/user:` 相邻的 token，
/// 但不能是以 `/` 开头的开关（如 `/persistent:no`），否则会把选项当密码。
/// 没有 `/user:`、或相邻位都是开关时不动，避免误盖共享路径。
fn rule_net_use_password(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) || !starts_with_ci(s, i, "net") {
            return None;
        }
        let b = s.as_bytes();
        let mut p = i + 3;
        if p >= b.len() || !is_space(b[p]) {
            return None;
        }
        while p < b.len() && (b[p] == b' ' || b[p] == b'\t') {
            p += 1;
        }
        if !starts_with_ci(s, p, "use") {
            return None;
        }
        let after = p + 3;
        if after < b.len() && !is_space(b[after]) {
            return None;
        }
        let end_line = line_end(s, after);
        let mut tokens: Vec<(usize, usize)> = Vec::new();
        let mut q = after;
        while q < end_line {
            while q < end_line && is_space(b[q]) {
                q += 1;
            }
            if q >= end_line {
                break;
            }
            let start = q;
            if b[q] == b'"' || b[q] == b'\'' {
                let quote = b[q];
                q += 1;
                while q < end_line && b[q] != quote {
                    q += 1;
                }
                if q < end_line {
                    q += 1;
                }
            } else {
                while q < end_line && !is_space(b[q]) {
                    q += 1;
                }
            }
            tokens.push((start, q));
        }
        for k in 0..tokens.len() {
            let (user_start, _) = tokens[k];
            if !starts_with_ci(s, user_start, "/user:") {
                continue;
            }
            // 先看 `/user:` 之后的 token：这是工单点名的 `<pw>` 在用户之后的写法。
            if let Some(&(pass_start, pass_end)) = tokens.get(k + 1)
                && !s[pass_start..pass_end].starts_with('/')
            {
                return Some(replace_span(s, i, pass_start, pass_end));
            }
            // 再回退到 `/user:` 之前的 token：兼容 `<pw> /user:...` 的老写法。
            // `k >= 2` 保证共享路径（tokens[0]）永远不会被当成密码。
            if k >= 2 {
                let (pass_start, pass_end) = tokens[k - 1];
                if !s[pass_start..pass_end].starts_with('/') {
                    return Some(replace_span(s, i, pass_start, pass_end));
                }
            }
        }
        None
    })
}

// ---- 9. Windows `cmdkey /pass:` ----

/// `cmdkey ... /pass:<pw>`：保留命令与 `/pass:`，只盖值。
fn rule_cmdkey_password(input: &str) -> String {
    const WORD: &str = "cmdkey";
    const FLAG: &str = "/pass:";

    rewrite_with(input, |s, i| {
        if prev_is_alnum(s, i) || !starts_with_ci(s, i, WORD) {
            return None;
        }
        let b = s.as_bytes();
        let after = i + WORD.len();
        if after < b.len() && is_word_byte(b[after]) {
            return None;
        }
        let end_line = line_end(s, after);
        let mut scan = after;
        while let Some(found) = find_ci(s, FLAG, scan) {
            if found >= end_line {
                return None;
            }
            let mut v = found + FLAG.len();
            while v < end_line && (b[v] == b' ' || b[v] == b'\t') {
                v += 1;
            }
            if let Some(end) = read_value(s, v, b"&;|") {
                return Some(replace_span(s, i, v, end));
            }
            scan = found + 1;
        }
        None
    })
}

// ---- 10. AWS ----

/// `AKIA` / `ASIA` + 16 位大写字母数字，前后必须是词边界，避免切到更长的串中间。
fn rule_aws_access_key(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_word(s, i) {
            return None;
        }
        let b = s.as_bytes();
        for prefix in AWS_KEY_PREFIXES {
            if !s[i..].starts_with(prefix) {
                continue;
            }
            let body_start = i + prefix.len();
            let body_end = body_start + AWS_KEY_BODY_LEN;
            if body_end > b.len() {
                continue;
            }
            let body = &b[body_start..body_end];
            if !body.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
                continue;
            }
            if b.get(body_end).is_some_and(|c| c.is_ascii_alphanumeric()) {
                continue;
            }
            return Some((body_end, REDACT_PLACEHOLDER.to_owned()));
        }
        None
    })
}

// ---- 11. GitHub token ----

/// `ghp_` / `gho_` / `ghu_` / `ghs_` / `ghr_` + 36 位以上；
/// 以及 `github_pat_` + 长串（字符集含下划线）。
fn rule_github_token(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_word(s, i) {
            return None;
        }
        let b = s.as_bytes();
        if s[i..].starts_with(GITHUB_FINE_PREFIX) {
            let start = i + GITHUB_FINE_PREFIX.len();
            let end = run_end(b, start, |c| c.is_ascii_alphanumeric() || c == b'_');
            if end - start >= GITHUB_FINE_BODY_MIN {
                return Some((end, REDACT_PLACEHOLDER.to_owned()));
            }
            return None;
        }
        for prefix in GITHUB_TOKEN_PREFIXES {
            if !s[i..].starts_with(prefix) {
                continue;
            }
            let start = i + prefix.len();
            let end = run_end(b, start, |c| c.is_ascii_alphanumeric());
            if end - start >= GITHUB_TOKEN_BODY_MIN {
                return Some((end, REDACT_PLACEHOLDER.to_owned()));
            }
        }
        None
    })
}

// ---- 12. OpenAI 风格 key ----

/// `sk-` + 20 位以上；`sk-proj-` / `sk-ant-` 的连字符与下划线一并算进正文。
fn rule_sk_style_key(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_word(s, i) || !s[i..].starts_with(SK_STYLE_PREFIX) {
            return None;
        }
        let b = s.as_bytes();
        let start = i + SK_STYLE_PREFIX.len();
        let end = run_end(b, start, |c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
        if end - start < SK_STYLE_BODY_MIN {
            return None;
        }
        Some((end, REDACT_PLACEHOLDER.to_owned()))
    })
}

// ---- 13. Slack token ----

/// `xoxb-` / `xoxp-` / `xoxa-` / `xoxr-` / `xoxs-` + 长串。
fn rule_slack_token(input: &str) -> String {
    rewrite_with(input, |s, i| {
        if prev_is_word(s, i) || !s[i..].starts_with(SLACK_PREFIX) {
            return None;
        }
        let b = s.as_bytes();
        let kind = i + SLACK_PREFIX.len();
        if kind + 1 >= b.len() {
            return None;
        }
        if !SLACK_KINDS.contains(&b[kind]) || b[kind + 1] != b'-' {
            return None;
        }
        let start = kind + 2;
        let end = run_end(b, start, |c| c.is_ascii_alphanumeric() || c == b'-');
        if end - start < SLACK_BODY_MIN {
            return None;
        }
        Some((end, REDACT_PLACEHOLDER.to_owned()))
    })
}

/// 把文本里的凭据替换成 `***`，其余内容（含换行、空格、标点、中文）原样保留。
pub fn redact(input: &str) -> String {
    let mut text = input.to_owned();
    for rule in RULES {
        text = rule(&text);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 断言整串相等（而不是 contains）：脱敏必须保留非凭据内容，含空格与换行。
    #[track_caller]
    fn assert_redacted(input: &str, expected: &str) {
        assert_eq!(redact(input), expected, "输入: {input}");
    }

    #[test]
    fn aws_access_key_is_masked() {
        // AKIA / ASIA 各一条；正文 16 位，取自 AWS 官方示例串。
        assert_redacted("key=AKIAIOSFODNN7EXAMPLE other=ASIAIOSFODNN7EXAMPLE", "key=*** other=***");
    }

    #[test]
    fn github_tokens_are_masked() {
        let classic = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
        let fine = "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
        assert_redacted(&format!("a={classic} b={fine}"), "a=*** b=***");
    }

    #[test]
    fn pem_private_key_block_is_masked() {
        let input = "head\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\nabc+/=\n-----END RSA PRIVATE KEY-----\ntail";
        assert_redacted(input, "head\n***\ntail");
    }

    #[test]
    fn authority_header_keeps_name_and_scheme() {
        let input = "Authorization: Bearer abc.def-123\nProxy-Authorization: Basic dXNlcjpwYXNz";
        assert_redacted(input, "Authorization: Bearer ***\nProxy-Authorization: Basic ***");
    }

    #[test]
    fn sshpass_password_is_masked() {
        let input = "sshpass -p 'p@ss word' ssh root@h\nsshpass -pS3cret scp a b";
        assert_redacted(input, "sshpass -p *** ssh root@h\nsshpass -p*** scp a b");
    }

    #[test]
    fn password_key_values_are_masked() {
        let input = "password=hunter2\npasswd: s3cret\nDB_PASSWORD = topsecret\n--password letmein";
        assert_redacted(input, "password=***\npasswd: ***\nDB_PASSWORD = ***\n--password ***");
    }

    #[test]
    fn connection_string_password_is_masked() {
        let input = "postgres://admin:s3cret@db.local:5432/app\nredis://:onlypass@cache:6379";
        assert_redacted(input, "postgres://admin:***@db.local:5432/app\nredis://:***@cache:6379");
    }

    #[test]
    fn jwt_is_masked() {
        let input = "token eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_abc-123 end";
        assert_redacted(input, "token *** end");
    }

    #[test]
    fn sk_style_keys_are_masked() {
        let input =
            "a sk-abcdefghijklmnopqrstuvwxyz0123456789 b sk-proj-abc123_def-456ghi789jkl012mno";
        assert_redacted(input, "a *** b ***");
    }

    #[test]
    fn slack_tokens_are_masked() {
        let input = "slack xoxb-123456789012-1234567890123-abcdefghijklmnopqrstuvwx ok";
        assert_redacted(input, "slack *** ok");
    }

    #[test]
    fn api_keys_are_masked() {
        let input = "api_key=abc123\napikey: def456\nX-Api-Key: ghi789\napi-key: jkl012";
        assert_redacted(input, "api_key=***\napikey: ***\nX-Api-Key: ***\napi-key: ***");
    }

    #[test]
    fn windows_credentials_are_masked() {
        // 两种密码位都要盖：`<pw> /user:...` 与 `/user:... <pw>`；无密码行必须原样保留。
        let input = "net use \\\\srv\\share p@ssw0rd /user:CORP\\bob /persistent:no\nnet use \\\\srv\\share /user:CORP\\bob hunter2\nnet use \\\\srv\\share /user:CORP\\bob /persistent:no\ncmdkey /generic:TERM /user:bob /pass:Secret123";
        let expected = "net use \\\\srv\\share *** /user:CORP\\bob /persistent:no\nnet use \\\\srv\\share /user:CORP\\bob ***\nnet use \\\\srv\\share /user:CORP\\bob /persistent:no\ncmdkey /generic:TERM /user:bob /pass:***";
        assert_redacted(input, expected);
    }

    #[test]
    fn mysql_password_flags_are_masked() {
        // `-P` 在 mysql 里是端口，按工单要求也盖；一行多个 flag 都要盖。
        let input = "mysql -u root -pS3cret db\nmysql -h db -P 3306 -u root -p pass123";
        assert_redacted(input, "mysql -u root -p*** db\nmysql -h db -P *** -u root -p ***");
    }

    #[test]
    fn multiline_pem_keeps_surrounding_text() {
        let input = "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nAAAABG5vbmUAAAAEbm9u\n-----END OPENSSH PRIVATE KEY-----\nafter";
        assert_redacted(input, "before\n***\nafter");
    }

    #[test]
    fn two_credentials_on_one_line_are_both_masked() {
        let input = "aws AKIAIOSFODNN7EXAMPLE token ghp_0123456789abcdefghijklmnopqrstuvwxyz";
        assert_redacted(input, "aws *** token ***");
    }

    #[test]
    fn text_without_credentials_is_unchanged() {
        let input = "hello world\n普通文本，没有凭据。\nfoo=bar";
        assert_redacted(input, input);
    }

    #[test]
    fn redact_is_idempotent() {
        let sample = "AKIAIOSFODNN7EXAMPLE\nAuthorization: Bearer abc123\npostgres://u:p@h/db\npassword=x\n-----BEGIN RSA PRIVATE KEY-----\nAAA\n-----END RSA PRIVATE KEY-----\n";
        let once = redact(sample);
        let twice = redact(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn placeholder_does_not_leak_length() {
        let input = "password=supersecretvalue";
        let out = redact(input);
        assert!(out.contains(REDACT_PLACEHOLDER));
        assert!(!out.contains("supersecretvalue"));
        assert!(out.len() < input.len());
    }

    #[test]
    fn non_ascii_text_is_preserved() {
        let input = "密码=测试值 password=abc123 中文保留";
        assert_redacted(input, "密码=测试值 password=*** 中文保留");
    }
}
