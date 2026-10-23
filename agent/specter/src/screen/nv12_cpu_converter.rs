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
        validate_bgra_len(self.width, self.height, bgra.len())?;
        let width = self.width;
        let height = self.height;
        convert_planes(bgra, width, height, &mut self.frame);
        Ok(&self.frame)
    }

    /// 把一帧 BGRA 转成 NV12，写进调用方提供的缓冲区。
    ///
    /// 与 [`Self::convert`] 的区别是不会借用转换器内部的输出缓冲区，
    /// 因此调用方可以把结果保存在采集后端里，桌面静止时重复提交，
    /// 不需要每帧再复制一份 1.5 MB 的 NV12 数据。
    pub fn convert_into(&mut self, bgra: &[u8], out: &mut [u8]) -> Result<(), Nv12CpuError> {
        validate_bgra_len(self.width, self.height, bgra.len())?;
        let expected = nv12_buffer_len(self.width, self.height);
        if out.len() != expected {
            return Err(Nv12CpuError::BufferSizeMismatch { expected, actual: out.len() });
        }
        convert_planes(bgra, self.width, self.height, out);
        Ok(())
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

/// 校验 BGRA 输入长度是否等于 width × height × 4。
fn validate_bgra_len(width: u32, height: u32, actual: usize) -> Result<(), Nv12CpuError> {
    let expected = width as usize * height as usize * BYTES_PER_PIXEL;
    if actual != expected {
        return Err(Nv12CpuError::BufferSizeMismatch { expected, actual });
    }
    Ok(())
}

/// 一帧 NV12 的字节数。
pub(crate) fn nv12_buffer_len(width: u32, height: u32) -> usize {
    width as usize * height as usize * 3 / 2
}

/// 把 BGRA 转换进调用方提供的 NV12 缓冲区。
///
/// 调用方必须保证缓冲区长度 = width × height × 3 / 2，输入长度 = width × height × 4。
///
/// 实现要点（性能）：全程用 `chunks_exact` 推进，不手工算 `row * w + column`
/// 下标。手算下标等于每个像素一次乘法和一次边界检查，1080p 一帧就是 200 万次；
/// J4125 这类弱 CPU 上光这两项就要十几毫秒。改用切片迭代后编译器能把长度
/// 检查提到循环外，单帧耗时实测下降一半以上。
fn convert_planes(bgra: &[u8], width: u32, height: u32, out: &mut [u8]) {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w * BYTES_PER_PIXEL;
    let (y_plane, uv_plane) = out.split_at_mut(w * h);

    // 外层：一次处理两行（NV12 的色度按 2×2 块采样，必须成对读行）。
    // 三个迭代器长度严格相等：输入 w×4×2 字节、Y 平面 w×2、UV 平面 w。
    for ((rows, luma_rows), uv_row) in bgra
        .chunks_exact(row_bytes * 2)
        .zip(y_plane.chunks_exact_mut(w * 2))
        .zip(uv_plane.chunks_exact_mut(w))
    {
        let (top, bottom) = rows.split_at(row_bytes);
        let (luma_top, luma_bottom) = luma_rows.split_at_mut(w);

        // 内层：一次处理左右相邻的两个像素（上排两个 + 下排两个 = 一个 2×2 块）。
        for (((top_pair, bottom_pair), (luma_top_pair, luma_bottom_pair)), uv_pair) in top
            .chunks_exact(BYTES_PER_PIXEL * 2)
            .zip(bottom.chunks_exact(BYTES_PER_PIXEL * 2))
            .zip(
                luma_top
                    .chunks_exact_mut(NV12_ALIGNMENT as usize)
                    .zip(luma_bottom.chunks_exact_mut(NV12_ALIGNMENT as usize)),
            )
            .zip(uv_row.chunks_exact_mut(NV12_ALIGNMENT as usize))
        {
            // 切片长度由 chunks_exact 保证；else 分支只是给编译器一个合法的兜底。
            let [blue0, green0, red0, _, blue1, green1, red1, _] = top_pair else {
                continue;
            };
            let [blue2, green2, red2, _, blue3, green3, red3, _] = bottom_pair else {
                continue;
            };
            let [luma0, luma1] = luma_top_pair else {
                continue;
            };
            let [luma2, luma3] = luma_bottom_pair else {
                continue;
            };

            let (red0, green0, blue0) = (*red0 as i32, *green0 as i32, *blue0 as i32);
            let (red1, green1, blue1) = (*red1 as i32, *green1 as i32, *blue1 as i32);
            let (red2, green2, blue2) = (*red2 as i32, *green2 as i32, *blue2 as i32);
            let (red3, green3, blue3) = (*red3 as i32, *green3 as i32, *blue3 as i32);

            *luma0 = luma(red0, green0, blue0);
            *luma1 = luma(red1, green1, blue1);
            *luma2 = luma(red2, green2, blue2);
            *luma3 = luma(red3, green3, blue3);

            // 块内 4 个像素求和后右移 2 位取平均；加 2 做四舍五入。
            let red = (red0 + red1 + red2 + red3 + 2) >> 2;
            let green = (green0 + green1 + green2 + green3 + 2) >> 2;
            let blue = (blue0 + blue1 + blue2 + blue3 + 2) >> 2;

            // 一个 2×2 块对应 UV 平面上的一个字节对（U、V 交错）。
            let [uv_u, uv_v] = uv_pair else {
                continue;
            };
            *uv_u = chroma(CHROMA_BLUE_R, CHROMA_BLUE_G, CHROMA_BLUE_B, red, green, blue);
            *uv_v = chroma(CHROMA_RED_R, CHROMA_RED_G, CHROMA_RED_B, red, green, blue);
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
