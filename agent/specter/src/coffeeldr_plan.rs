//! COFF 元数据解析与进程级缓存。
//!
//! BOF 同一份目标文件常被反复执行（内置文件/进程/剪贴板等命令每次请求都会走
//! 加载器）；节表、符号表、重定位项与外部符号名都是只读元数据，不需要每次重读。
//! 这里按 `(object 字节哈希, 入口函数名)` 缓存解析结果（最多
//! [`MAX_CACHED_PLANS`] 份），运行期仍然每次重新分配并释放可执行节映像与近跳板页。
//!
//! 缓存值不可变且通过 `Arc` 共享，多个 BOF 线程可同时读取同一份计划。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tracing::{info, warn};

/// COFF 文件头固定长度，单位字节。
const COFF_HEADER_SIZE: usize = 20;
/// 节头固定长度，单位字节。
const SECTION_HEADER_SIZE: usize = 40;
/// 符号表项固定长度，单位字节。
const SYMBOL_SIZE: usize = 18;
/// 重定位项固定长度，单位字节。
const RELOCATION_SIZE: usize = 10;
/// COFF 机器类型：AMD64。
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
/// 缓存容量上限：避免反复切换不同 BOF 时缓存无界增长。
const MAX_CACHED_PLANS: usize = 32;
/// FNV-1a 64 位 offset basis。
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64 位质数。
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// 分隔 object 字节与函数名的哈希标记。
const HASH_SEPARATOR: u8 = 0xFF;
/// 节映像的页对齐大小，单位字节（Windows 页大小）。
pub(crate) const SECTION_PAGE_SIZE: usize = 4096;

/// 单个节的缓存布局。
#[derive(Clone, Copy)]
pub(crate) struct CachedSection {
    /// 节名去掉前导 `.` 与 `$` 后缀后的字符，最多 8 字节（如 `pdata` / `xdata`）。
    pub(crate) name_chars: [u8; 8],
    /// `name_chars` 的有效长度。
    pub(crate) name_len: usize,
    /// 节在目标文件中的原始数据长度，单位字节。
    pub(crate) size_of_raw_data: u32,
    /// 节原始数据在目标文件中的起始偏移，单位字节。
    pub(crate) pointer_to_raw_data: u32,
    /// 节在运行期映像中的页对齐长度，单位字节；0 表示空节。
    pub(crate) aligned_size: usize,
    /// 节属性位（`IMAGE_SCN_*`），用于决定最终内存保护。
    pub(crate) characteristics: u32,
}

/// 单条重定位项的缓存形式。
#[derive(Clone, Copy)]
pub(crate) struct CachedRelocation {
    /// 重定位所属节的下标。
    pub(crate) section_idx: usize,
    /// 需要打补丁的位置相对所在节基址的偏移，单位字节。
    pub(crate) virtual_address: u32,
    /// 引用的符号表索引。
    pub(crate) symbol_index: usize,
    /// 重定位类型（`IMAGE_REL_AMD64_*`）。
    pub(crate) reloc_type: u16,
}

/// 符号表中一个条目的目标缓存。
///
/// 符号地址 = 节基址 + `value`；`section_idx == None` 表示非节符号/悬空索引，
/// 原始逻辑下这类符号解析出的地址恒为 0。
#[derive(Clone, Copy)]
pub(crate) struct CachedSymbol {
    /// 所属节下标；`None` 表示地址恒为 0。
    pub(crate) section_idx: Option<usize>,
    /// 符号在所属节内的偏移，单位字节。
    pub(crate) value: u32,
}

/// 一份 COFF 对象的只读元数据计划。
pub(crate) struct CoffPlan {
    /// 节布局，按节表顺序排列。
    pub(crate) sections: Vec<CachedSection>,
    /// 符号目标表，下标与符号表索引一一对应（含 aux 符号占位）。
    pub(crate) symbols: Vec<CachedSymbol>,
    /// 外部符号索引 → 符号名（`IMAGE_SYM_CLASS_EXTERNAL` 且 `section_number == 0`）。
    pub(crate) external_symbols: HashMap<usize, String>,
    /// 重定位项，按节顺序展开。
    pub(crate) relocations: Vec<CachedRelocation>,
    /// 入口点：`(节下标, 节内偏移)`；未找到入口函数时为 `None`。
    pub(crate) entry_point: Option<(usize, u32)>,
}

/// 缓存键：内容哈希 + 对象长度（双保险降低碰撞影响）。
type PlanKey = (u64, usize);

/// 进程级计划缓存。
fn plan_cache() -> &'static Mutex<HashMap<PlanKey, Arc<CoffPlan>>> {
    static CACHE: OnceLock<Mutex<HashMap<PlanKey, Arc<CoffPlan>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 计算缓存键：对流式字节与入口函数名做 FNV-1a 哈希。
fn plan_key(object_data: &[u8], function_name: &str) -> PlanKey {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in object_data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash ^= u64::from(HASH_SEPARATOR);
    hash = hash.wrapping_mul(FNV_PRIME);
    for &byte in function_name.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    (hash, object_data.len())
}

/// 从缓存取一份已解析计划。
fn cache_get(key: PlanKey) -> Option<Arc<CoffPlan>> {
    plan_cache().lock().ok()?.get(&key).cloned()
}

/// 写入缓存；超过上限时淘汰任意一条旧条目。
fn cache_insert(key: PlanKey, plan: Arc<CoffPlan>) {
    let Ok(mut cache) = plan_cache().lock() else {
        return;
    };
    if cache.len() >= MAX_CACHED_PLANS
        && !cache.contains_key(&key)
        && let Some(oldest_key) = cache.keys().next().copied()
    {
        cache.remove(&oldest_key);
    }
    cache.insert(key, plan);
}

/// 读取小端 u16；调用方已保证偏移在范围内。
fn read_u16_le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

/// 读取小端 u32；调用方已保证偏移在范围内。
fn read_u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

/// 不分配 String 判断符号名是否等于 `expected`（短名内联 / 长名走字符串表）。
fn symbol_name_equals(
    object_data: &[u8],
    sym_offset: usize,
    str_table_offset: usize,
    expected: &str,
) -> bool {
    if sym_offset + 8 > object_data.len() {
        return false;
    }
    let name_bytes = &object_data[sym_offset..sym_offset + 8];
    let expected_bytes = expected.as_bytes();
    if read_u32_le(name_bytes, 0) == 0 {
        let str_off = read_u32_le(name_bytes, 4) as usize;
        let Some(start) = str_table_offset.checked_add(str_off) else {
            return false;
        };
        if start >= object_data.len() {
            return false;
        }
        let end = object_data[start..]
            .iter()
            .position(|&b| b == 0)
            .map_or(object_data.len(), |p| start + p);
        &object_data[start..end] == expected_bytes
    } else {
        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(8);
        &name_bytes[..end] == expected_bytes
    }
}

/// 读取符号名并转成 String（仅外部符号需要名称，避免每条符号都分配）。
fn symbol_name(object_data: &[u8], sym_offset: usize, str_table_offset: usize) -> String {
    let name_bytes = &object_data[sym_offset..sym_offset + 8];
    let first_four = read_u32_le(name_bytes, 0);
    if first_four == 0 {
        // 长名：4 字节零 + 4 字节字符串表偏移。
        let str_off = read_u32_le(name_bytes, 4) as usize;
        let start = str_table_offset.saturating_add(str_off);
        if start < object_data.len() {
            let end = object_data[start..]
                .iter()
                .position(|&b| b == 0)
                .map_or(object_data.len(), |p| start + p);
            String::from_utf8_lossy(&object_data[start..end]).to_string()
        } else {
            String::new()
        }
    } else {
        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(8);
        String::from_utf8_lossy(&name_bytes[..end]).to_string()
    }
}

/// 载入（或从缓存取）一份 COFF 元数据计划；格式非法时返回 `None`。
pub(crate) fn load(object_data: &[u8], function_name: &str) -> Option<Arc<CoffPlan>> {
    let key = plan_key(object_data, function_name);
    if let Some(plan) = cache_get(key) {
        return Some(plan);
    }
    let plan = Arc::new(parse(object_data, function_name)?);
    cache_insert(key, Arc::clone(&plan));
    Some(plan)
}

/// 解析 COFF 头、节表、符号表、外部符号与重定位表。
fn parse(object_data: &[u8], function_name: &str) -> Option<CoffPlan> {
    if object_data.len() < COFF_HEADER_SIZE {
        return None;
    }

    let machine = read_u16_le(object_data, 0);
    let num_sections = read_u16_le(object_data, 2) as usize;
    let num_symbols = read_u32_le(object_data, 12) as usize;
    let size_of_optional_header = read_u16_le(object_data, 16) as usize;
    let sym_table_offset = read_u32_le(object_data, 8) as usize;

    if machine != IMAGE_FILE_MACHINE_AMD64 {
        warn!(machine, "BOF: unsupported COFF machine type");
        return None;
    }
    info!(
        sections = num_sections,
        symbols = num_symbols,
        obj_size = object_data.len(),
        "BOF: COFF header parsed"
    );

    let sec_table_offset = COFF_HEADER_SIZE + size_of_optional_header;

    // ── 节表 ────────────────────────────────────────────────────────────
    struct RawSection<'a> {
        name: &'a [u8],
        size_of_raw_data: u32,
        virtual_size: u32,
        pointer_to_raw_data: u32,
        pointer_to_relocations: u32,
        number_of_relocations: u16,
        characteristics: u32,
    }

    let mut raw_sections: Vec<RawSection<'_>> = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let off = sec_table_offset.checked_add(i.checked_mul(SECTION_HEADER_SIZE)?)?;
        if off.checked_add(SECTION_HEADER_SIZE)? > object_data.len() {
            return None;
        }
        raw_sections.push(RawSection {
            name: &object_data[off..off + 8],
            virtual_size: read_u32_le(object_data, off + 8),
            size_of_raw_data: read_u32_le(object_data, off + 16),
            pointer_to_raw_data: read_u32_le(object_data, off + 20),
            pointer_to_relocations: read_u32_le(object_data, off + 24),
            number_of_relocations: read_u16_le(object_data, off + 32),
            characteristics: read_u32_le(object_data, off + 36),
        });
    }

    let mut sections = Vec::with_capacity(num_sections);
    for raw in &raw_sections {
        let mut name_chars = [0u8; 8];
        let mut name_len = 0usize;
        for &byte in raw.name {
            if byte == 0 || byte == b'$' {
                break;
            }
            if name_len < 8 {
                name_chars[name_len] = byte;
                name_len += 1;
            }
        }
        let size = std::cmp::max(raw.size_of_raw_data, raw.virtual_size) as usize;
        let aligned_size = if size == 0 {
            0
        } else {
            size.checked_add(SECTION_PAGE_SIZE - 1)? & !(SECTION_PAGE_SIZE - 1)
        };
        sections.push(CachedSection {
            name_chars,
            name_len,
            size_of_raw_data: raw.size_of_raw_data,
            pointer_to_raw_data: raw.pointer_to_raw_data,
            aligned_size,
            characteristics: raw.characteristics,
        });
    }

    // ── 字符串表与符号表 ────────────────────────────────────────────────
    let str_table_offset = sym_table_offset.checked_add(num_symbols.checked_mul(SYMBOL_SIZE)?)?;

    let mut symbols: Vec<CachedSymbol> = Vec::with_capacity(num_symbols);
    let mut external_symbols: HashMap<usize, String> = HashMap::new();
    let mut entry_point: Option<(usize, u32)> = None;

    let mut sym_idx = 0usize;
    while sym_idx < num_symbols {
        let sym_off = sym_table_offset.checked_add(sym_idx.checked_mul(SYMBOL_SIZE)?)?;
        if sym_off.checked_add(SYMBOL_SIZE)? > object_data.len() {
            break;
        }

        let value = read_u32_le(object_data, sym_off + 8);
        let section_number = read_u16_le(object_data, sym_off + 12) as i16;
        let storage_class = object_data[sym_off + 16];
        let aux_count = object_data[sym_off + 17] as usize;

        let target = if section_number > 0 {
            let sec_idx = (section_number - 1) as usize;
            if sec_idx < num_sections {
                CachedSymbol { section_idx: Some(sec_idx), value }
            } else {
                CachedSymbol { section_idx: None, value: 0 }
            }
        } else {
            CachedSymbol { section_idx: None, value: 0 }
        };

        // Storage class 2 = IMAGE_SYM_CLASS_EXTERNAL
        if storage_class == 2 && section_number == 0 {
            external_symbols.insert(sym_idx, symbol_name(object_data, sym_off, str_table_offset));
        }

        // 入口函数：与原始逻辑一致，同名符号后出现的覆盖先出现的。
        if section_number > 0
            && symbol_name_equals(object_data, sym_off, str_table_offset, function_name)
        {
            let sec_idx = (section_number - 1) as usize;
            if sec_idx < num_sections {
                entry_point = Some((sec_idx, value));
            }
        }

        symbols.push(target);
        // aux 符号占用独立索引，补零占位保持索引对齐。
        symbols
            .extend(std::iter::repeat_n(CachedSymbol { section_idx: None, value: 0 }, aux_count));
        sym_idx = sym_idx.saturating_add(aux_count);
        sym_idx += 1;
    }

    // ── 重定位表 ────────────────────────────────────────────────────────
    let mut relocations = Vec::new();
    for (section_idx, raw) in raw_sections.iter().enumerate() {
        if raw.number_of_relocations == 0 {
            continue;
        }
        let reloc_offset = raw.pointer_to_relocations as usize;
        for r in 0..raw.number_of_relocations as usize {
            let Some(roff) = reloc_offset.checked_add(r.checked_mul(RELOCATION_SIZE)?) else {
                break;
            };
            if roff.checked_add(RELOCATION_SIZE).is_none_or(|end| end > object_data.len()) {
                break;
            }
            relocations.push(CachedRelocation {
                section_idx,
                virtual_address: read_u32_le(object_data, roff),
                symbol_index: read_u32_le(object_data, roff + 4) as usize,
                reloc_type: read_u16_le(object_data, roff + 8),
            });
        }
    }

    Some(CoffPlan { sections, symbols, external_symbols, relocations, entry_point })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 真实 BOF 产物：两次加载应命中同一份缓存计划且入口点存在。
    #[test]
    fn real_object_is_parsed_and_cached() {
        let obj = include_bytes!("../bofs/rportfwd/rportfwd.o");
        let first = load(obj, "go").expect("rportfwd.o 应可解析");
        let second = load(obj, "go").expect("第二次加载应命中缓存");
        assert!(Arc::ptr_eq(&first, &second), "同一对象重复加载应复用缓存计划");
        assert!(first.entry_point.is_some(), "应找到入口函数 go");
        assert!(!first.sections.is_empty(), "应解析出节表");
        assert!(
            first.external_symbols.values().any(|name| name.contains("Beacon")),
            "应解析出 Beacon API 外部符号"
        );
    }

    /// 入口函数名参与缓存键：不同入口名不能错误共享入口点。
    #[test]
    fn cache_key_includes_function_name() {
        let obj = include_bytes!("../bofs/rportfwd/rportfwd.o");
        let go = load(obj, "go").expect("go 入口应可解析");
        let other = load(obj, "not_a_real_entry").expect("解析不应依赖入口是否存在");
        assert!(!Arc::ptr_eq(&go, &other), "不同入口函数名应使用不同计划");
        assert!(go.entry_point.is_some());
        assert!(other.entry_point.is_none());
    }

    /// 截断对象返回 None，不 panic、不污染缓存。
    #[test]
    fn truncated_object_returns_none() {
        let obj = include_bytes!("../bofs/rportfwd/rportfwd.o");
        assert!(load(&obj[..COFF_HEADER_SIZE], "go").is_none());
    }
}
