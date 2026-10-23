//! CPU 版 BGRA → NV12 转换器，供 GDI 兜底路径使用。
//!
//! 为什么需要它：GDI 采集到的画面本来就在 CPU 内存里，而虚拟机上的
//! Basic Display Adapter 连 D3D11 设备都创建不出来，GPU 版
//! [`super::nv12_converter::Nv12Converter`] 无法使用。这里用纯 CPU 做
//! BT.709 有限范围转换，结果与 GPU 版参数一致，接收端不需要改解码设置。
//!
//! 输出布局就是 Media Foundation 软件编码器要的内存布局：
//! 先是 `width × height` 字节的 Y 平面，紧接着是 `width × (height / 2)`
//! 字节的 UV 平面（每个 2×2 块共用一个 Cb/Cr 对，按 U、V 交错存放）。
//!
//! 性能：1280×800 一帧约 100 万像素，release 下单帧几毫秒；
//! 这是兜底路径，正常硬件机器仍然走 DXGI + GPU 转换，不经过这里。

/// BT.709 亮度系数（定点 8 位）：
/// `Y = 16 + (47R + 157G + 16B) / 256`，R/G/B 取 0–255。
const LUMA_R: i32 = 47;
/// 见 [`LUMA_R`]。
const LUMA_G: i32 = 157;
/// 见 [`LUMA_R`]。
const LUMA_B: i32 = 16;

/// BT.709 蓝色差系数（定点 8 位）：`Cb = 128 + (-26R - 86G + 112B) / 256`。
const CHROMA_BLUE_R: i32 = -26;
/// 见 [`CHROMA_BLUE_R`]。
const CHROMA_BLUE_G: i32 = -86;
/// 见 [`CHROMA_BLUE_R`]。
const CHROMA_BLUE_B: i32 = 112;

/// BT.709 红色差系数（定点 8 位）：`Cr = 128 + (112R - 102G - 10B) / 256`。
const CHROMA_RED_R: i32 = 112;
/// 见 [`CHROMA_RED_R`]。
const CHROMA_RED_G: i32 = -102;
/// 见 [`CHROMA_RED_R`]。
const CHROMA_RED_B: i32 = -10;

/// 有限范围亮度的下限（16 = 黑）。
const LUMA_MIN: i32 = 16;
/// 有限范围亮度的上限（235 = 白）。
const LUMA_MAX: i32 = 235;
/// 有限范围色度的下限。
const CHROMA_MIN: i32 = 16;
/// 有限范围色度的上限。
const CHROMA_MAX: i32 = 240;

/// 色度中性值（无彩色）。
const CHROMA_NEUTRAL: i32 = 128;
/// 8 位定点数的四舍五入偏置（2^7）。
const FIXED_POINT_ROUNDING: i32 = 128;
/// 定点数的小数位数（8 位）。
const FIXED_POINT_SHIFT: u32 = 8;

/// 每像素字节数：BGRA。
const BYTES_PER_PIXEL: usize = 4;
/// NV12 要求宽高都是偶数。
const NV12_ALIGNMENT: u32 = 2;

/// CPU 转换错误。
#[derive(Debug, thiserror::Error)]
pub enum Nv12CpuError {
    /// 宽高为 0 或不是偶数。
    #[error("CPU NV12 转换尺寸非法：{width}x{height}（要求偶数且非 0）")]
    InvalidDimensions {
        /// 帧宽度，单位像素。
        width: u32,
        /// 帧高度，单位像素。
        height: u32,
    },

    /// 输入缓冲区长度与宽高不匹配。
    #[error("CPU NV12 转换输入长度不匹配：期望 {expected} 字节，实际 {actual} 字节")]
    BufferSizeMismatch {
        /// 按 `width × height × 4` 计算出的期望长度。
        expected: usize,
        /// 实际传入切片的长度。
        actual: usize,
    },
}

/// CPU 版 NV12 转换器。
///
/// 内部只有一块可复用的输出缓冲区，没有 GPU 资源，构造不会失败。
pub struct Nv12CpuConverter {
    /// 帧宽度，单位像素。
    width: u32,
    /// 帧高度，单位像素。
    height: u32,
    /// 复用的 NV12 输出缓冲区，长度 = width × height × 3 / 2。
    frame: Vec<u8>,
}

impl Nv12CpuConverter {
    /// 创建转换器。
    pub fn new(width: u32, height: u32) -> Result<Self, Nv12CpuError> {
        if width == 0 || height == 0 || width % NV12_ALIGNMENT != 0 || height % NV12_ALIGNMENT != 0
        {
            return Err(Nv12CpuError::InvalidDimensions { width, height });
        }
        Ok(Self { width, height, frame: vec![0; nv12_buffer_len(width, height)] })
    }

    /// 把一帧 BGRA 转成 NV12，返回本帧的 NV12 字节。
    ///
    /// 返回值在下一次调用 `convert()` 之前有效。
    pub fn convert(&mut self, bgra: &[u8]) -> Result<&[u8], Nv12CpuError> {
        let expected = self.width as usize * self.height as usize * BYTES_PER_PIXEL;
        if bgra.len() != expected {
            return Err(Nv12CpuError::BufferSizeMismatch { expected, actual: bgra.len() });
        }
        convert_planes(bgra, self.width, self.height, &mut self.frame);
        Ok(&self.frame)
    }

    /// 帧宽度，单位像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 帧高度，单位像素。
    pub fn height(&self) -> u32 {
        self.height
    }
}

/// 一帧 NV12 的字节数。
fn nv12_buffer_len(width: u32, height: u32) -> usize {
    width as usize * height as usize * 3 / 2
}

/// 把 BGRA 转换进调用方提供的 NV12 缓冲区。
///
/// 调用方必须保证缓冲区长度 = width × height × 3 / 2，输入长度 = width × height × 4。
fn convert_planes(bgra: &[u8], width: u32, height: u32, out: &mut [u8]) {
    let w = width as usize;
    let h = height as usize;
    let (y_plane, uv_plane) = out.split_at_mut(w * h);

    // 按 2×2 块处理：块内 4 个像素各算一个亮度，色度取 4 个像素的平均，
    // 与 NV12 的 4:2:0 采样方式一致。
    for block_y in 0..h / 2 {
        for block_x in 0..w / 2 {
            let mut sum_r = 0i32;
            let mut sum_g = 0i32;
            let mut sum_b = 0i32;

            for dy in 0..2 {
                let row = block_y * 2 + dy;
                for dx in 0..2 {
                    let column = block_x * 2 + dx;
                    let index = (row * w + column) * BYTES_PER_PIXEL;
                    let blue = bgra[index] as i32;
                    let green = bgra[index + 1] as i32;
                    let red = bgra[index + 2] as i32;

                    y_plane[row * w + column] = luma(red, green, blue);
                    sum_r += red;
                    sum_g += green;
                    sum_b += blue;
                }
            }

            // 4 个像素求和后右移 2 位取平均；加 2 做四舍五入。
            let red = (sum_r + 2) >> 2;
            let green = (sum_g + 2) >> 2;
            let blue = (sum_b + 2) >> 2;

            let uv_index = (block_y * (w / 2) + block_x) * 2;
            uv_plane[uv_index] =
                chroma(CHROMA_BLUE_R, CHROMA_BLUE_G, CHROMA_BLUE_B, red, green, blue);
            uv_plane[uv_index + 1] =
                chroma(CHROMA_RED_R, CHROMA_RED_G, CHROMA_RED_B, red, green, blue);
        }
    }
}

/// 计算 BT.709 有限范围亮度。
fn luma(red: i32, green: i32, blue: i32) -> u8 {
    let value = LUMA_MIN
        + ((LUMA_R * red + LUMA_G * green + LUMA_B * blue + FIXED_POINT_ROUNDING)
            >> FIXED_POINT_SHIFT);
    value.clamp(LUMA_MIN, LUMA_MAX) as u8
}

/// 计算一个色度分量（Cb 或 Cr），BT.709 有限范围。
fn chroma(
    coefficient_r: i32,
    coefficient_g: i32,
    coefficient_b: i32,
    red: i32,
    green: i32,
    blue: i32,
) -> u8 {
    let value = CHROMA_NEUTRAL
        + ((coefficient_r * red
            + coefficient_g * green
            + coefficient_b * blue
            + FIXED_POINT_ROUNDING)
            >> FIXED_POINT_SHIFT);
    value.clamp(CHROMA_MIN, CHROMA_MAX) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一帧纯色 BGRA。
    fn solid_bgra(width: u32, height: u32, blue: u8, green: u8, red: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(width as usize * height as usize * BYTES_PER_PIXEL);
        for _ in 0..width * height {
            data.extend_from_slice(&[blue, green, red, 0xFF]);
        }
        data
    }

    /// 黑色应落在有限范围的 16，色度为中性 128。
    #[test]
    fn black_maps_to_studio_range() {
        let input = solid_bgra(4, 4, 0, 0, 0);
        let mut output = vec![0u8; nv12_buffer_len(4, 4)];
        convert_planes(&input, 4, 4, &mut output);
        assert!(output[..16].iter().all(|value| *value == 16));
        assert!(output[16..].iter().all(|value| *value == 128));
    }

    /// 白色应落在有限范围的 235，色度为中性 128。
    #[test]
    fn white_maps_to_studio_range() {
        let input = solid_bgra(4, 4, 255, 255, 255);
        let mut output = vec![0u8; nv12_buffer_len(4, 4)];
        convert_planes(&input, 4, 4, &mut output);
        assert!(output[..16].iter().all(|value| *value == 235));
        assert!(output[16..].iter().all(|value| *value == 128));
    }

    /// 纯红应得到偏高的 Cr、偏低的 Cb，验证色度系数方向没写反。
    #[test]
    fn red_has_expected_chroma_direction() {
        let input = solid_bgra(2, 2, 0, 0, 255);
        let mut output = vec![0u8; nv12_buffer_len(2, 2)];
        convert_planes(&input, 2, 2, &mut output);
        let u = output[4];
        let v = output[5];
        assert!(u < 128, "纯红的 Cb 应低于中性值，实际 {u}");
        assert!(v > 128, "纯红的 Cr 应高于中性值，实际 {v}");
    }

    /// 尺寸非法时必须拒绝。
    #[test]
    fn rejects_invalid_dimensions() {
        assert!(Nv12CpuConverter::new(0, 2).is_err());
        assert!(Nv12CpuConverter::new(3, 2).is_err());
        assert!(Nv12CpuConverter::new(4, 2).is_ok());
    }

    /// 输入长度不匹配时必须报错。
    #[test]
    fn rejects_wrong_input_length() {
        let mut converter = Nv12CpuConverter::new(4, 2).expect("4x2 应合法");
        let error = converter.convert(&[0u8; 31]).expect_err("长度不足应报错");
        assert!(matches!(error, Nv12CpuError::BufferSizeMismatch { expected: 32, actual: 31 }));
    }
}
