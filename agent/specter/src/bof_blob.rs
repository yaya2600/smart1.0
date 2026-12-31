//! 内嵌 BOF 目标文件的打包格式。
//!
//! `build.rs` 把 `bofs/<name>/<name>.o` 逐字节 XOR 掩码后写进 `OUT_DIR`，
//! 产物里不再出现可直接 strings/YARA 命中的 COFF 明文（包括符号名与 BOF
//! 内的路径字符串）。这里在运行时还原；掩码函数与 `build.rs` 的
//! `mask_byte` 必须逐位一致。
//!
//! 注意：这是防静态签名的混淆，不是加密——能读到进程内存仍能看到明文，
//! 密钥也没有保密意义。

/// 掩码种子。与 `build.rs` 的 `SEED` 相同。
const SEED: u64 = 0x51_4B_53_4D_41_52_54_00;

/// 单字节掩码：按字节下标参与 64 位混合，避免固定单字节 XOR。
fn mask_byte(index: u64) -> u8 {
    let mut key = SEED ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    key ^= key >> 33;
    key = key.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    key ^= key >> 33;
    (key & 0xFF) as u8
}

/// 还原 `build.rs` 打包的 BOF 目标文件。
pub(crate) fn unpack(packed: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(packed.len());
    for (i, byte) in packed.iter().enumerate() {
        out.push(*byte ^ mask_byte(i as u64));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_roundtrip_with_build_mask() {
        let plain: Vec<u8> = (0u16..=255).map(|b| b as u8).collect();
        let packed: Vec<u8> =
            plain.iter().enumerate().map(|(i, b)| b ^ mask_byte(i as u64)).collect();
        assert_eq!(unpack(&packed), plain);
    }
}
