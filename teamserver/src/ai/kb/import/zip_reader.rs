//! 最小只读 ZIP 解析：DOCX 本质是一个 ZIP 包，这里只做「列条目 + 取一个条目」。
//!
//! 覆盖范围按 DOCX 实际形态裁剪：
//! 1. 只认中央目录给出的元数据，不跟随数据描述符（bit 3）；
//! 2. 只支持 stored（0）与 deflate（8）两种压缩方法；
//! 3. 不校验 CRC32——文件来自操作员本地磁盘，读坏了由 XML 解析层暴露；
//! 4. 不支持 ZIP64（32 MB 导入上限内不会出现）。

use super::inflate::{InflateError, inflate_raw};

/// 中央目录结束记录（EOCD）签名。
const EOCD_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
/// 中央目录条目签名。
const CENTRAL_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
/// 本地文件头签名。
const LOCAL_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
/// EOCD 固定部分长度（不含注释）。
const EOCD_FIXED_LENGTH: usize = 22;
/// EOCD 注释最长 65535 字节；从这个窗口向前找 EOCD 即可覆盖合法文件。
const EOCD_SEARCH_WINDOW: usize = 65_535 + EOCD_FIXED_LENGTH;
/// 压缩方法：原样存储。
const METHOD_STORED: u16 = 0;
/// 压缩方法：deflate。
const METHOD_DEFLATE: u16 = 8;
/// ZIP64 占位值；出现即视为不支持。
const ZIP64_MARKER: u32 = 0xFFFF_FFFF;

/// ZIP 解析失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ZipError {
    /// 找不到 EOCD，文件不是 ZIP 或尾部被截断。
    NotZip,
    /// 目录/条目偏移越界。
    Truncated,
    /// 签名不符，说明偏移算错了。
    BadSignature,
    /// 压缩方法不在支持范围。
    UnsupportedMethod(u16),
    /// 条目声称的大小与实际解出的字节数不一致。
    SizeMismatch,
    /// 命中 ZIP64 占位值。
    UnsupportedZip64,
    /// 内部 deflate 解压失败。
    Inflate(InflateError),
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotZip => write!(formatter, "找不到 ZIP 中央目录结束记录"),
            Self::Truncated => write!(formatter, "ZIP 结构越界或被截断"),
            Self::BadSignature => write!(formatter, "ZIP 结构签名不符"),
            Self::UnsupportedMethod(method) => write!(formatter, "不支持的 ZIP 压缩方法 {method}"),
            Self::SizeMismatch => write!(formatter, "ZIP 条目解压后大小与目录不一致"),
            Self::UnsupportedZip64 => write!(formatter, "不支持 ZIP64 条目"),
            Self::Inflate(error) => write!(formatter, "ZIP 条目解压失败: {error}"),
        }
    }
}

impl From<InflateError> for ZipError {
    fn from(error: InflateError) -> Self {
        Self::Inflate(error)
    }
}

/// 一个中央目录条目；只保留 DOCX 抽取需要的字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZipEntry {
    /// 条目名（ZIP 内相对路径，例如 `word/document.xml`）。
    pub(crate) name: String,
    /// 压缩方法：0 = stored，8 = deflate。
    pub(crate) method: u16,
    /// 压缩后字节数。
    pub(crate) compressed_size: usize,
    /// 解压后字节数；用于校验与输出上限。
    pub(crate) uncompressed_size: usize,
    /// 本地文件头之后、压缩数据之前的偏移。
    pub(crate) data_offset: usize,
}

/// 读一个小端 u16；越界报截断。
fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, ZipError> {
    let slice = bytes.get(offset..offset + 2).ok_or(ZipError::Truncated)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

/// 读一个小端 u32；越界报截断。
fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ZipError> {
    let slice = bytes.get(offset..offset + 4).ok_or(ZipError::Truncated)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 从尾部向前找 EOCD；返回 EOCD 起始偏移。
fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < EOCD_FIXED_LENGTH {
        return None;
    }
    let start = bytes.len().saturating_sub(EOCD_SEARCH_WINDOW);
    (start..=bytes.len() - EOCD_FIXED_LENGTH)
        .rev()
        .find(|&offset| bytes[offset..offset + 4] == EOCD_SIGNATURE)
}

/// 列出一个 ZIP 的全部条目。
pub(crate) fn read_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>, ZipError> {
    let eocd = find_eocd(bytes).ok_or(ZipError::NotZip)?;
    let entry_count = usize::from(read_u16(bytes, eocd + 10)?);
    let directory_offset = read_u32(bytes, eocd + 16)? as usize;
    if directory_offset == ZIP64_MARKER as usize || entry_count == usize::from(u16::MAX) {
        // 条目数 0xFFFF 只是「可能还有 ZIP64 记录」的提示，真正判定看目录偏移。
        if directory_offset == ZIP64_MARKER as usize {
            return Err(ZipError::UnsupportedZip64);
        }
    }

    let mut entries = Vec::with_capacity(entry_count);
    let mut cursor = directory_offset;
    for _ in 0..entry_count {
        if bytes.get(cursor..cursor + 4) != Some(CENTRAL_SIGNATURE.as_slice()) {
            return Err(ZipError::BadSignature);
        }
        let method = read_u16(bytes, cursor + 10)?;
        let compressed_size = read_u32(bytes, cursor + 20)?;
        let uncompressed_size = read_u32(bytes, cursor + 24)?;
        let name_length = usize::from(read_u16(bytes, cursor + 28)?);
        let extra_length = usize::from(read_u16(bytes, cursor + 30)?);
        let comment_length = usize::from(read_u16(bytes, cursor + 32)?);
        let local_offset = read_u32(bytes, cursor + 42)?;
        if compressed_size == ZIP64_MARKER || uncompressed_size == ZIP64_MARKER {
            return Err(ZipError::UnsupportedZip64);
        }
        let name_bytes =
            bytes.get(cursor + 46..cursor + 46 + name_length).ok_or(ZipError::Truncated)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        let local_offset = local_offset as usize;
        if bytes.get(local_offset..local_offset + 4) != Some(LOCAL_SIGNATURE.as_slice()) {
            return Err(ZipError::BadSignature);
        }
        let local_name_length = usize::from(read_u16(bytes, local_offset + 26)?);
        let local_extra_length = usize::from(read_u16(bytes, local_offset + 28)?);
        let data_offset = local_offset + 30 + local_name_length + local_extra_length;
        entries.push(ZipEntry {
            name,
            method,
            compressed_size: compressed_size as usize,
            uncompressed_size: uncompressed_size as usize,
            data_offset,
        });
        cursor += 46 + name_length + extra_length + comment_length;
    }
    Ok(entries)
}

/// 按名字找条目；同名条目取第一个。
pub(crate) fn find_entry<'a>(entries: &'a [ZipEntry], name: &str) -> Option<&'a ZipEntry> {
    entries.iter().find(|entry| entry.name == name)
}

/// 解出一个条目的原始字节；`max_output` 用于挡解压炸弹。
pub(crate) fn read_entry_data(
    bytes: &[u8],
    entry: &ZipEntry,
    max_output: usize,
) -> Result<Vec<u8>, ZipError> {
    if entry.uncompressed_size > max_output {
        return Err(ZipError::Inflate(InflateError::OutputLimitExceeded));
    }
    let compressed = bytes
        .get(entry.data_offset..entry.data_offset + entry.compressed_size)
        .ok_or(ZipError::Truncated)?;
    match entry.method {
        METHOD_STORED => {
            if compressed.len() != entry.uncompressed_size {
                return Err(ZipError::SizeMismatch);
            }
            Ok(compressed.to_vec())
        }
        METHOD_DEFLATE => {
            let output = inflate_raw(compressed, max_output)?;
            if output.len() != entry.uncompressed_size {
                return Err(ZipError::SizeMismatch);
            }
            Ok(output)
        }
        other => Err(ZipError::UnsupportedMethod(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个 stored 条目 ZIP（验收脚本与单测共用；CRC 填 0 不在读取范围内）。
    pub(crate) fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut output: Vec<u8> = Vec::new();
        let mut directory: Vec<u8> = Vec::new();
        for (name, payload) in files {
            let local_offset = output.len() as u32;
            output.extend_from_slice(&LOCAL_SIGNATURE);
            output.extend_from_slice(&20u16.to_le_bytes()); // 解压所需版本
            output.extend_from_slice(&0u16.to_le_bytes()); // 通用标志
            output.extend_from_slice(&METHOD_STORED.to_le_bytes());
            output.extend_from_slice(&0u16.to_le_bytes()); // 修改时间
            output.extend_from_slice(&0u16.to_le_bytes()); // 修改日期
            output.extend_from_slice(&0u32.to_le_bytes()); // CRC32（不校验）
            output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            output.extend_from_slice(&(name.len() as u16).to_le_bytes());
            output.extend_from_slice(&0u16.to_le_bytes()); // 额外字段长度
            output.extend_from_slice(name.as_bytes());
            output.extend_from_slice(payload);

            directory.extend_from_slice(&CENTRAL_SIGNATURE);
            directory.extend_from_slice(&20u16.to_le_bytes()); // 创建版本
            directory.extend_from_slice(&20u16.to_le_bytes()); // 解压所需版本
            directory.extend_from_slice(&0u16.to_le_bytes()); // 通用标志
            directory.extend_from_slice(&METHOD_STORED.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes()); // 修改时间
            directory.extend_from_slice(&0u16.to_le_bytes()); // 修改日期
            directory.extend_from_slice(&0u32.to_le_bytes()); // CRC32（不校验）
            directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes()); // 额外字段长度
            directory.extend_from_slice(&0u16.to_le_bytes()); // 注释长度
            directory.extend_from_slice(&0u16.to_le_bytes()); // 起始磁盘号
            directory.extend_from_slice(&0u16.to_le_bytes()); // 内部属性
            directory.extend_from_slice(&0u32.to_le_bytes()); // 外部属性
            directory.extend_from_slice(&local_offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_offset = output.len() as u32;
        output.extend_from_slice(&directory);
        output.extend_from_slice(&EOCD_SIGNATURE);
        output.extend_from_slice(&0u16.to_le_bytes()); // 当前磁盘号
        output.extend_from_slice(&0u16.to_le_bytes()); // 目录起始磁盘号
        output.extend_from_slice(&(files.len() as u16).to_le_bytes());
        output.extend_from_slice(&(files.len() as u16).to_le_bytes());
        output.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        output.extend_from_slice(&directory_offset.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes()); // 注释长度
        output
    }

    /// 列条目并原样取回 stored 内容。
    #[test]
    fn reads_stored_entries() {
        let zip = build_stored_zip(&[("word/document.xml", b"<w:document/>"), ("x.txt", b"abc")]);
        let entries = read_entries(&zip).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "word/document.xml");
        let data = read_entry_data(&zip, &entries[0], 1024).unwrap();
        assert_eq!(data, b"<w:document/>");
    }

    /// 非 ZIP 输入必须报 NotZip。
    #[test]
    fn rejects_non_zip() {
        assert_eq!(read_entries(b"not a zip at all, definitely not"), Err(ZipError::NotZip));
    }

    /// 截断的 ZIP 在解析本地头时越界，报 Truncated 或 BadSignature。
    #[test]
    fn rejects_truncated_zip() {
        let zip = build_stored_zip(&[("a", b"payload")]);
        let truncated = &zip[..zip.len() - 10];
        let result = read_entries(truncated);
        assert!(matches!(
            result,
            Err(ZipError::NotZip) | Err(ZipError::Truncated) | Err(ZipError::BadSignature)
        ));
    }
}
