//! RFC 1951 raw deflate 解压：DOCX（ZIP 内的 deflate 条目）与 PDF（`/FlateDecode`
//! 流）共用同一份内核。
//!
//! 为什么不引第三方 crate：仓库对索引/导入功能有「不新增依赖」的约束，而这里
//! 需要的子集很小——三种块（stored / fixed Huffman / dynamic Huffman）加 LZ77
//! 回引，不涉及 zlib 头、CRC32 与字典。
//!
//! 已知边界：
//! 1. 只接受 raw deflate；带 2 字节 zlib 头（`0x78 0x9C` 等）的流由调用方自行跳过；
//! 2. 输出上限由调用方传入，超限立刻报错，用来挡 zip bomb / 解压炸弹；
//! 3. 不支持 FDICT 预设字典——DOCX 与 PDF 生成器都不用。

/// Huffman 码的最大码长（RFC 1951 §3.2.7）。
const MAX_CODE_BITS: usize = 15;
/// 动态块里 literal/length 码表的最小条目数（257 个符号的基数）。
const MIN_LITERAL_CODES: usize = 257;
/// 动态块里 distance 码表的最小条目数。
const MIN_DISTANCE_CODES: usize = 1;
/// 动态块里码长码表的最小条目数。
const MIN_CODE_LENGTH_CODES: usize = 4;
/// 码长码表按该顺序读取 3 位长度（RFC 1951 §3.2.7 的 permutation）。
const CODE_LENGTH_ORDER: [usize; 19] =
    [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
/// 长度码 257..=285 的基值（索引 0 对应符号 257）。
const LENGTH_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// 长度码的附加位数（与 [`LENGTH_BASE`] 同下标）。
const LENGTH_EXTRA: [u32; 29] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
/// 距离码 0..=29 的基值。
const DISTANCE_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
/// 距离码的附加位数（与 [`DISTANCE_BASE`] 同下标）。
const DISTANCE_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// 块结束符：literal/length 码表里的 256 号符号。
const END_OF_BLOCK: u16 = 256;
/// 长度码起始符号：257 对应 [`LENGTH_BASE`] 的下标 0。
const LENGTH_SYMBOL_BASE: u16 = 257;

/// deflate 解压失败的原因；调用方按「跳过这条流」处理即可。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InflateError {
    /// 位流在读完所需位数之前就结束了。
    Truncated,
    /// 块类型只有 0/1/2，其余值说明数据损坏或不是 deflate。
    BadBlockType(u32),
    /// 码长表不满足前缀码条件（Kraft 不等式被打破）。
    BadCodeLengths,
    /// 解码时落到了一条不存在的码上。
    BadHuffmanCode,
    /// 回引距离超过已输出的字节数，说明引用了不存在的历史。
    BadDistance,
    /// 输出超过调用方给的字节上限。
    OutputLimitExceeded,
    /// stored 块的 NLEN 不是 LEN 的按位取反。
    BadStoredLength,
}

impl std::fmt::Display for InflateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => write!(formatter, "deflate 位流被截断"),
            Self::BadBlockType(value) => write!(formatter, "未知 deflate 块类型 {value}"),
            Self::BadCodeLengths => write!(formatter, "Huffman 码长表非法"),
            Self::BadHuffmanCode => write!(formatter, "Huffman 码无对应符号"),
            Self::BadDistance => write!(formatter, "LZ77 回引距离越界"),
            Self::OutputLimitExceeded => write!(formatter, "解压输出超过上限"),
            Self::BadStoredLength => write!(formatter, "stored 块长度校验失败"),
        }
    }
}

/// LSB-first 位读取器：deflate 按「低位在前」打包位流。
struct BitReader<'a> {
    /// 原始字节。
    bytes: &'a [u8],
    /// 已消费的位数（0 起）。
    bit_position: usize,
}

impl<'a> BitReader<'a> {
    /// 包一层字节切片。
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_position: 0 }
    }

    /// 读 `count` 位（最多 16 位），返回低位对齐的整数。
    fn bits(&mut self, count: u32) -> Result<u32, InflateError> {
        let mut value = 0u32;
        for index in 0..count {
            let byte_index = self.bit_position >> 3;
            let Some(byte) = self.bytes.get(byte_index) else {
                return Err(InflateError::Truncated);
            };
            // 位顺序：当前字节的第 (bit_position % 8) 位是该次读取的最低位。
            let bit = (byte >> (self.bit_position & 7)) & 1;
            value |= u32::from(bit) << index;
            self.bit_position += 1;
        }
        Ok(value)
    }

    /// 对齐到下一个字节边界；stored 块与原始字节读取前必须调用。
    fn align_to_byte(&mut self) {
        self.bit_position = (self.bit_position + 7) & !7;
    }

    /// 从当前字节边界读一段原始字节。
    fn take_bytes(&mut self, length: usize) -> Result<&'a [u8], InflateError> {
        self.align_to_byte();
        let start = self.bit_position >> 3;
        let end = start.checked_add(length).ok_or(InflateError::Truncated)?;
        let slice = self.bytes.get(start..end).ok_or(InflateError::Truncated)?;
        self.bit_position = end << 3;
        Ok(slice)
    }
}

/// 规范 Huffman 表：按码长计数 + 按码字顺序排列的符号表。
struct Huffman {
    /// 每种码长的码字数量；下标 0 不使用（长度为 0 表示符号不出现）。
    counts: [u16; MAX_CODE_BITS + 1],
    /// 按「先短码后长码、同长按符号值升序」排好的符号。
    symbols: Vec<u16>,
}

impl Huffman {
    /// 由码长表构建；`lengths[i]` 是符号 `i` 的码长（0 表示不出现）。
    fn from_lengths(lengths: &[u8]) -> Result<Self, InflateError> {
        let mut counts = [0u16; MAX_CODE_BITS + 1];
        for &length in lengths {
            if usize::from(length) > MAX_CODE_BITS {
                return Err(InflateError::BadCodeLengths);
            }
            counts[usize::from(length)] += 1;
        }
        // Kraft 不等式：每个码长最多容纳 2^(15-len) 个码字，逐层扣减剩余空间。
        let mut left: i32 = 1;
        for &count in &counts[1..] {
            left <<= 1;
            left -= i32::from(count);
            if left < 0 {
                return Err(InflateError::BadCodeLengths);
            }
        }
        // 每种码长的起始下标：短码在前，同长按符号值升序。
        let mut offsets = [0usize; MAX_CODE_BITS + 1];
        for length in 1..MAX_CODE_BITS {
            offsets[length + 1] = offsets[length] + usize::from(counts[length]);
        }
        let total: usize = lengths.iter().filter(|length| **length != 0).count();
        let mut symbols = vec![0u16; total];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length != 0 {
                let slot = offsets[usize::from(length)];
                symbols[slot] = symbol as u16;
                offsets[usize::from(length)] = slot + 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    /// 逐位读码字并返回符号；走不到合法码字时报 [`InflateError::BadHuffmanCode`]。
    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, InflateError> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;
        for length in 1..=MAX_CODE_BITS {
            code |= reader.bits(1)? as i32;
            let count = i32::from(self.counts[length]);
            let offset = code - first;
            if offset < count {
                let slot = index + offset as usize;
                return self.symbols.get(slot).copied().ok_or(InflateError::BadHuffmanCode);
            }
            index += count as usize;
            // 下一个码长的码字整体左移一位后继续比较。
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(InflateError::BadHuffmanCode)
    }
}

/// 固定 Huffman 表（BTYPE=1）：literal 288 个符号，distance 32 个符号。
fn fixed_tables() -> Result<(Huffman, Huffman), InflateError> {
    let mut literal_lengths = [0u8; 288];
    for (symbol, length) in literal_lengths.iter_mut().enumerate() {
        *length = match symbol {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let distance_lengths = [5u8; 32];
    Ok((Huffman::from_lengths(&literal_lengths)?, Huffman::from_lengths(&distance_lengths)?))
}

/// 读动态块（BTYPE=2）的两张码表。
fn read_dynamic_tables(reader: &mut BitReader<'_>) -> Result<(Huffman, Huffman), InflateError> {
    let literal_count = reader.bits(5)? as usize + MIN_LITERAL_CODES;
    let distance_count = reader.bits(5)? as usize + MIN_DISTANCE_CODES;
    let code_length_count = reader.bits(4)? as usize + MIN_CODE_LENGTH_CODES;
    let mut code_length_lengths = [0u8; 19];
    for &slot in CODE_LENGTH_ORDER.iter().take(code_length_count) {
        code_length_lengths[slot] = reader.bits(3)? as u8;
    }
    let code_length_table = Huffman::from_lengths(&code_length_lengths)?;

    let total = literal_count + distance_count;
    let mut lengths = vec![0u8; total];
    let mut index = 0usize;
    while index < total {
        let symbol = code_length_table.decode(reader)?;
        match symbol {
            0..=15 => {
                lengths[index] = symbol as u8;
                index += 1;
            }
            16 => {
                // 16：重复上一个码长 3-6 次；前面没有码长时非法。
                if index == 0 {
                    return Err(InflateError::BadCodeLengths);
                }
                let repeat = 3 + reader.bits(2)? as usize;
                let previous = lengths[index - 1];
                if index + repeat > total {
                    return Err(InflateError::BadCodeLengths);
                }
                lengths[index..index + repeat].fill(previous);
                index += repeat;
            }
            17 => {
                // 17：连续 3-10 个零长度。
                let repeat = 3 + reader.bits(3)? as usize;
                if index + repeat > total {
                    return Err(InflateError::BadCodeLengths);
                }
                index += repeat;
            }
            18 => {
                // 18：连续 11-138 个零长度。
                let repeat = 11 + reader.bits(7)? as usize;
                if index + repeat > total {
                    return Err(InflateError::BadCodeLengths);
                }
                index += repeat;
            }
            _ => return Err(InflateError::BadCodeLengths),
        }
    }
    let literal = Huffman::from_lengths(&lengths[..literal_count])?;
    let distance = Huffman::from_lengths(&lengths[literal_count..])?;
    Ok((literal, distance))
}

/// 确认再加 `additional` 字节不会越过 `max_output`。
fn ensure_output_room(
    current: usize,
    additional: usize,
    max_output: usize,
) -> Result<(), InflateError> {
    let total = current.checked_add(additional).ok_or(InflateError::OutputLimitExceeded)?;
    if total > max_output {
        return Err(InflateError::OutputLimitExceeded);
    }
    Ok(())
}

/// 解一个 stored 块（BTYPE=0）：4 字节头 + 原样字节。
fn inflate_stored(
    reader: &mut BitReader<'_>,
    out: &mut Vec<u8>,
    max_output: usize,
) -> Result<(), InflateError> {
    let header = reader.take_bytes(4)?;
    let length = usize::from(u16::from_le_bytes([header[0], header[1]]));
    let complement = u16::from_le_bytes([header[2], header[3]]);
    if length as u16 != !complement {
        return Err(InflateError::BadStoredLength);
    }
    ensure_output_room(out.len(), length, max_output)?;
    out.extend_from_slice(reader.take_bytes(length)?);
    Ok(())
}

/// 用给定码表解完一个 Huffman 块，直到读到块结束符。
fn inflate_huffman(
    reader: &mut BitReader<'_>,
    out: &mut Vec<u8>,
    max_output: usize,
    literal_table: &Huffman,
    distance_table: &Huffman,
) -> Result<(), InflateError> {
    loop {
        let symbol = literal_table.decode(reader)?;
        match symbol {
            0..=255 => {
                ensure_output_room(out.len(), 1, max_output)?;
                out.push(symbol as u8);
            }
            END_OF_BLOCK => return Ok(()),
            _ => {
                let length_index = usize::from(symbol - LENGTH_SYMBOL_BASE);
                let Some(&length_base) = LENGTH_BASE.get(length_index) else {
                    return Err(InflateError::BadHuffmanCode);
                };
                let length = length_base + reader.bits(LENGTH_EXTRA[length_index])? as usize;

                let distance_symbol = distance_table.decode(reader)? as usize;
                let Some(&distance_base) = DISTANCE_BASE.get(distance_symbol) else {
                    return Err(InflateError::BadHuffmanCode);
                };
                let distance =
                    distance_base + reader.bits(DISTANCE_EXTRA[distance_symbol])? as usize;
                if distance > out.len() {
                    return Err(InflateError::BadDistance);
                }
                ensure_output_room(out.len(), length, max_output)?;
                // 允许重叠复制：距离 1 时就是「重复上一个字节」，逐字节 push 天然正确。
                let start = out.len() - distance;
                for offset in 0..length {
                    let byte = out[start + offset];
                    out.push(byte);
                }
            }
        }
    }
}

/// 解压一段 raw deflate 数据；输出最多 `max_output` 字节。
///
/// 调用方通常传 `KNOWLEDGE_IMPORT_MAX_FILE_BYTES`（32 MB）作为上限。
pub(crate) fn inflate_raw(input: &[u8], max_output: usize) -> Result<Vec<u8>, InflateError> {
    let mut reader = BitReader::new(input);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let final_block = reader.bits(1)? == 1;
        let block_type = reader.bits(2)?;
        match block_type {
            0 => inflate_stored(&mut reader, &mut out, max_output)?,
            1 => {
                let (literal_table, distance_table) = fixed_tables()?;
                inflate_huffman(
                    &mut reader,
                    &mut out,
                    max_output,
                    &literal_table,
                    &distance_table,
                )?;
            }
            2 => {
                let (literal_table, distance_table) = read_dynamic_tables(&mut reader)?;
                inflate_huffman(
                    &mut reader,
                    &mut out,
                    max_output,
                    &literal_table,
                    &distance_table,
                )?;
            }
            other => return Err(InflateError::BadBlockType(other)),
        }
        if final_block {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把十六进制常量转成字节；样本直接来自 .NET `DeflateStream`（raw deflate）。
    fn hex(text: &str) -> Vec<u8> {
        let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        compact
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    /// 固定 Huffman 块：`hello`。
    #[test]
    fn inflates_fixed_huffman_text() {
        let output = inflate_raw(&hex("cb48cdc9c90700"), 1024).unwrap();
        assert_eq!(output, b"hello");
    }

    /// stored 块：中文短句（不可压缩，编码器直接原样存）。
    #[test]
    fn inflates_stored_block() {
        let encoded =
            hex("011f00e0ff444f4358206465666c61746520e4b8ade69687e6aeb5e890bde6b58be8af95");
        let output = inflate_raw(&encoded, 1024).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "DOCX deflate 中文段落测试");
    }

    /// 动态 Huffman 块 + 长距离回引。
    #[test]
    fn inflates_dynamic_huffman_with_back_references() {
        let encoded = hex(
            "0bc94855282ccd4cce56482aca2fcf5348cbaf50c82acd2d2856c82f4b2d5228c94855c849acaa5448c94fd7530821413100",
        );
        let output = inflate_raw(&encoded, 4096).unwrap();
        let expected = "The quick brown fox jumps over the lazy dog. \
                        The quick brown fox jumps over the lazy dog.";
        assert_eq!(String::from_utf8(output).unwrap(), expected);
    }

    /// 输出上限必须硬生效（防解压炸弹）。
    #[test]
    fn rejects_output_over_limit() {
        let encoded = hex(
            "0bc94855282ccd4cce56482aca2fcf5348cbaf50c82acd2d2856c82f4b2d5228c94855c849acaa5448c94fd7530821413100",
        );
        let result = inflate_raw(&encoded, 16);
        assert_eq!(result, Err(InflateError::OutputLimitExceeded));
    }

    /// 截断的数据必须报错而不是返回半截结果。
    #[test]
    fn rejects_truncated_stream() {
        let result = inflate_raw(&hex("cb48cdc9"), 1024);
        assert_eq!(result, Err(InflateError::Truncated));
    }

    /// 空输入没有任何块，按截断处理。
    #[test]
    fn rejects_empty_input() {
        assert_eq!(inflate_raw(&[], 1024), Err(InflateError::Truncated));
    }
}
