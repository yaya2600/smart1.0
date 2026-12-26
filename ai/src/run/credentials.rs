//! AI 供应商 API Key 解析：环境变量、数据库明文密钥与本地凭证文件。
//!
//! 从 `run.rs` 拆出，避免运行时主文件混杂文件系统与环境解析细节。

/// 从环境变量、界面保存的密钥或凭证文件解析供应商密钥。
///
/// 顺序固定：非空环境变量 → 界面保存的明文密钥 → `ApiKeyFile`。返回值只
/// 包含密钥本身；所有失败原因只提变量名与文件路径，绝不带出文件内容或密钥
/// 片段。
///
/// `base_dirs` 是相对 `ApiKeyFile` 的候选基准目录，按顺序追加在进程
/// 工作目录之后：Windows 双击 exe 时工作目录是 exe 目录，而 profile 常
/// 在仓库根，只按 cwd 解析会误判成「文件不存在」。
pub(super) fn resolve_api_key(
    env_name: &str,
    db_secret: Option<&str>,
    file: &str,
    base_dirs: &[std::path::PathBuf],
) -> Result<Option<String>, String> {
    let env_name = env_name.trim();
    if !env_name.is_empty()
        && let Ok(value) = std::env::var(env_name)
    {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(Some(value.to_owned()));
        }
    }

    // 设置页填过的密钥优先于凭证文件；覆盖顺序写死在这里，别在调用方重复。
    if let Some(secret) = db_secret {
        let secret = secret.trim();
        if !secret.is_empty() {
            return Ok(Some(secret.to_owned()));
        }
    }

    let file = file.trim();
    if file.is_empty() {
        return Ok(None);
    }

    // 命中第一个真实存在的候选；都不存在时只报尝试过的路径，不带文件内容。
    let candidates = credential_path_candidates(file, base_dirs);
    for path in &candidates {
        if path.is_file() {
            let raw = std::fs::read_to_string(path)
                .map_err(|error| format!("读取凭证文件 `{}` 失败：{error}", path.display()))?;
            return match parse_credential_file(&raw) {
                Some(key) => Ok(Some(key)),
                None => Err(format!("凭证文件 `{}` 没有可用内容", path.display())),
            };
        }
    }
    let tried = candidates
        .iter()
        .map(|path| format!("`{}`", path.display()))
        .collect::<Vec<_>>()
        .join("、");
    Err(format!("读取凭证文件失败：以下路径都不存在：{tried}"))
}

/// 解析凭证文件内容。
///
/// 支持三种常见写法，取第一条有效行：
/// - 裸 key；
/// - `KEY=VALUE`；
/// - `export KEY=VALUE`。
///
/// 以 `#` 开头的行与空行忽略；值两侧的单双引号会被去掉。
pub(super) fn parse_credential_file(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let value = line.split_once('=').map_or(line, |(_, value)| value).trim();
        let value = value.trim_matches(|character| character == '"' || character == '\'').trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

/// 生成 `ApiKeyFile` 的候选路径。
///
/// 绝对路径与 `~/` 开头的路径原样展开；相对路径先按进程工作目录（历史
/// 行为，保持已有部署不变），再按调用方给的基准目录逐个拼接。候选按
/// 顺序去重，避免 cwd 与基准目录相同导致重复尝试。
pub(super) fn credential_path_candidates(
    file: &str,
    base_dirs: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    use std::path::Path;

    if Path::new(file).is_absolute() || file.starts_with("~/") || file.starts_with("~\\") {
        return vec![expand_home(file)];
    }

    let mut candidates: Vec<std::path::PathBuf> = Vec::with_capacity(base_dirs.len() + 1);
    candidates.push(std::path::PathBuf::from(file));
    for base in base_dirs {
        let candidate = base.join(file);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// 展开路径开头的 `~`，Windows 用 `USERPROFILE`，其余用 `HOME`。
pub(super) fn expand_home(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        let home =
            std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
        return std::path::Path::new(&home).join(rest);
    }
    std::path::PathBuf::from(path)
}
