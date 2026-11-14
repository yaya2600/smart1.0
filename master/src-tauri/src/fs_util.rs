//! 下载落盘的公共工具：文件名清洗与同名去重。
//!
//! 为什么单独成模块：HTTP 下载代理（`api.rs`）与文件传输页的本地写入
//! （`local_fs.rs`）都要把外部给的文件名变成可安全落盘的路径，两处规则必须
//! 完全一致，否则同一份文件经不同入口会得到不同的名字。这里只做纯字符串与
//! 路径计算：不碰 HTTP、不碰 Tauri，便于脱离界面单独测试。

use std::path::{Path, PathBuf};

/// 文件名最大保留长度（字符数）。过长会让 Windows 路径超限，截断即可。
const MAX_FILE_NAME_CHARS: usize = 120;

/// 同名文件最多尝试的重命名次数；超过后直接报错，避免死循环。
const MAX_DEDUPE_ATTEMPTS: u32 = 100;

/// 清洗服务端给的文件名，得到可安全落盘的名字。
///
/// 规则：路径分隔符与 Windows 非法字符替换成下划线，控制字符替换成下划线，
/// 去掉首尾的点与空格，按字符截断到上限；清洗后为空时回落到 `payload.bin`。
/// 服务端返回的 name 来自构建记录，不能直接拼路径（可能是 `../x`）。
pub(crate) fn sanitize_download_name(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = match ch {
            // Windows 文件名非法字符统一替换，避免落盘失败或目录穿越
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        cleaned.push(mapped);
    }
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return "payload.bin".to_string();
    }
    // 按字符截断，避免把 UTF-8 多字节序列切断
    let truncated: String = cleaned.chars().take(MAX_FILE_NAME_CHARS).collect();
    if truncated.is_empty() { "payload.bin".to_string() } else { truncated }
}

/// 在目录内为文件名找一个不冲突的落盘路径：`name.ext` → `name (1).ext`。
///
/// 返回第一个不存在的候选路径；同名文件超过上限时报错而不是覆盖用户文件。
pub(crate) fn dedupe_path(dir: &Path, file_name: &str) -> Result<PathBuf, String> {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("payload");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    for index in 1..=MAX_DEDUPE_ATTEMPTS {
        let next_name = if ext.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{ext}")
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err(format!("too many files with the same name in {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 清洗时必须把目录分隔符与 Windows 非法字符一并替换，且去掉开头的点，
    /// 否则 `../x` 之类的输入能穿透到上级目录。
    #[test]
    fn replaces_separators_and_illegal_chars() {
        let cleaned = sanitize_download_name("../a<b>:c?.bin");
        assert_eq!(cleaned, "_a_b__c_.bin");
    }

    /// 全是点或空白时清洗结果为空，必须回落到固定名，不能返回空文件名。
    #[test]
    fn falls_back_when_name_becomes_empty() {
        assert_eq!(sanitize_download_name("..."), "payload.bin");
        assert_eq!(sanitize_download_name("   "), "payload.bin");
    }

    /// 超长名字按字符截断：多字节字符不能被切成半个，长度也要落在上限内。
    #[test]
    fn truncates_by_chars_without_splitting_utf8() {
        let raw = "中".repeat(MAX_FILE_NAME_CHARS * 2);
        let cleaned = sanitize_download_name(&raw);
        assert_eq!(cleaned.chars().count(), MAX_FILE_NAME_CHARS);
        assert!(cleaned.chars().all(|ch| ch == '中'));
    }

    /// 同名文件已存在时按 `名 (序号).扩展名` 递增，直到找到空位。
    #[test]
    fn dedupe_appends_index_for_existing_files() {
        let dir = unique_temp_dir();
        std::fs::create_dir_all(&dir).expect("创建临时目录失败");
        std::fs::write(dir.join("a.bin"), b"x").expect("写入占位文件失败");
        std::fs::write(dir.join("a (1).bin"), b"x").expect("写入占位文件失败");

        let target = dedupe_path(&dir, "a.bin").expect("去重失败");
        assert_eq!(target.file_name().and_then(|name| name.to_str()), Some("a (2).bin"));

        // 无冲突时原样返回，不额外加序号。
        let free = dedupe_path(&dir, "b.bin").expect("去重失败");
        assert_eq!(free, dir.join("b.bin"));

        std::fs::remove_dir_all(&dir).expect("清理临时目录失败");
    }

    /// 生成本次测试独占的临时目录，避免并行测试互相踩到同名文件。
    fn unique_temp_dir() -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("smartlink-fs-util-{}-{nanos}", std::process::id()))
    }
}
