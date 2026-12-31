//! 编译期字符串哈希（FNV-1a 64 位）。
//!
//! 只用于把敏感符号名折叠成 `u64` 常量参与比较：调用点必须写在 `const`
//! 初始化里，名字字面量在编译期求值后不会进入产物的只读数据。

/// FNV-1a 64 位。
pub(crate) const fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0usize;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

/// 按名称哈希读取环境变量。名字字面量只在调用方的 const 初始化器里，
/// 产物中不会出现可被 `strings` 命中的变量名。
pub(crate) fn env_var_hashed(name_hash: u64) -> Option<std::ffi::OsString> {
    for (key, value) in std::env::vars_os() {
        if let Some(text) = key.to_str()
            && fnv1a64(text.as_bytes()) == name_hash
        {
            return Some(value);
        }
    }
    None
}
