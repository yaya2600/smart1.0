//! 源码指纹：把参与编译的源文件内容压成稳定摘要，供载荷缓存键使用。
//!
//! 背景：载荷缓存是按内容寻址的落盘缓存，一旦命中就直接返回上一次的字节。
//! 如果缓存键里只有版本号、架构、配置这些维度，改完 agent 源码但没动版本号时
//! 键保持不变，就会拿到旧载荷 —— 回归测试因此可能测到的是旧包。
//! 这里把源码树的「相对路径 + 长度 + 内容」纳入指纹，源码一改键就变。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// 计算指纹时跳过的目录名（构建产物、版本库、依赖缓存）。
///
/// 这些目录的内容不参与编译输入，而且可能很大；把它们算进来只会让每次
/// 构建都多读几十 MB，却不会让键更准确。
const SKIPPED_DIR_NAMES: &[&str] =
    &["target", ".git", "node_modules", "bin", "obj", "build", "dist", "__pycache__", ".venv"];

/// 超过这个大小的文件只哈希「路径 + 长度」，不读内容。
///
/// 单位：字节。16 MiB 远大于任何源码文件，只作为异常大文件的保护阈值，
/// 避免误放进去的镜像/压缩包把一次构建阻塞几秒。
const MAX_CONTENT_HASH_BYTES: u64 = 16 * 1024 * 1024;

/// 计算源码树的内容指纹（十六进制 SHA-256）。
///
/// 文件按相对路径排序后逐个喂给哈希器，因此同一份内容总是得到同一个指纹，
/// 与文件系统返回顺序无关。符号链接会被跳过（避免目录环）；根目录不存在时
/// 返回 `NotFound`，由调用方决定如何提示。
pub(crate) fn source_fingerprint(root: &Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    files.sort();

    let mut hasher = Sha256::new();
    for relative in files {
        let path = root.join(&relative);
        let metadata = std::fs::metadata(&path)?;
        // 路径本身也进哈希：新增/删除/改名文件同样必须让指纹变化。
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        // 长度进哈希，保证「只改长度不读内容」的超大文件也能被发现。
        hasher.update(metadata.len().to_le_bytes());
        hasher.update(b"\0");
        if metadata.len() <= MAX_CONTENT_HASH_BYTES {
            let bytes = std::fs::read(&path)?;
            hasher.update(Sha256::digest(&bytes));
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 计算单个文件的内容指纹（十六进制 SHA-256）。
///
/// 用于源码树之外、但同样决定产物的输入，例如 staged shellcode 的
/// C 模板 `payloads/templates/MainStager.c`。
pub(crate) fn file_fingerprint(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

/// 递归收集 `root` 下的普通文件，返回相对于 `root` 的路径。
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    // 排序只影响遍历顺序，最终指纹仍以排序后的相对路径为准；这里排序是为了
    // 让递归过程本身也确定，便于出现问题时逐步复现。
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let skip =
                entry.file_name().to_str().is_some_and(|name| SKIPPED_DIR_NAMES.contains(&name));
            if skip {
                continue;
            }
            collect_files(root, &path, out)?;
        } else if file_type.is_file() {
            let relative = path.strip_prefix(root).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "source file path escaped its source root",
                )
            })?;
            out.push(relative.to_path_buf());
        }
    }
    Ok(())
}
