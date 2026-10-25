//! 图片容器格式识别。
//!
//! 截图类 loot 的实际格式取决于 Agent 家族：Archon / Specter 返回 24 位 BMP，
//! Phantom 返回 PNG。历史实现只按 `kind=screenshot` 就写死 `image/png` 和
//! `.png` 后缀，导致 Windows 家族下载到的 BMP 被标成 PNG、浏览器无法直接预览。
//! 这里统一按字节魔数判定，文件名后缀只作为兜底线索。

/// 图片格式；只覆盖本项目 Agent 实际会返回的两种容器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageFormat {
    /// PNG：`89 50 4E 47 0D 0A 1A 0A`。
    Png,
    /// BMP：`42 4D`（ASCII "BM"）。
    Bmp,
    /// 未识别：按二进制附件处理，不伪装成图片。
    Unknown,
}

impl ImageFormat {
    /// 读取的魔数字节数上限；BMP 只需前 2 字节，PNG 需要 8 字节。
    pub(crate) const SNIFF_LEN: usize = 8;

    /// 按字节前缀识别图片格式。
    pub(crate) fn sniff(bytes: &[u8]) -> Self {
        const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

        if bytes.starts_with(PNG_MAGIC) {
            Self::Png
        } else if bytes.starts_with(b"BM") {
            Self::Bmp
        } else {
            Self::Unknown
        }
    }

    /// 落盘扩展名；Unknown 用 `bin`，避免把未知字节伪装成图片。
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Bmp => "bmp",
            Self::Unknown => "bin",
        }
    }

    /// HTTP `Content-Type`；Unknown 回落到通用二进制。
    pub(crate) fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Bmp => "image/bmp",
            Self::Unknown => "application/octet-stream",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PNG 魔术字节必须识别为 PNG。
    #[test]
    fn sniff_png() {
        let bytes = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
        assert_eq!(ImageFormat::sniff(&bytes), ImageFormat::Png);
        assert_eq!(ImageFormat::sniff(&bytes).extension(), "png");
        assert_eq!(ImageFormat::sniff(&bytes).content_type(), "image/png");
    }

    /// Archon / Specter 的 BMP 头必须识别为 BMP。
    #[test]
    fn sniff_bmp() {
        let bytes = [b'B', b'M', 0x36, 0x00, 0x0C, 0x00];
        assert_eq!(ImageFormat::sniff(&bytes), ImageFormat::Bmp);
        assert_eq!(ImageFormat::sniff(&bytes).extension(), "bmp");
        assert_eq!(ImageFormat::sniff(&bytes).content_type(), "image/bmp");
    }

    /// 未知字节（含空数据）不能冒充图片。
    #[test]
    fn sniff_unknown() {
        assert_eq!(ImageFormat::sniff(&[]), ImageFormat::Unknown);
        assert_eq!(ImageFormat::sniff(b"hello"), ImageFormat::Unknown);
        assert_eq!(ImageFormat::Unknown.extension(), "bin");
        assert_eq!(ImageFormat::Unknown.content_type(), "application/octet-stream");
    }
}
