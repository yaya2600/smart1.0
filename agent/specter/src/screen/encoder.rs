//! 统一编码器入口：默认硬件编码，硬件不可用时自动降级到软件（S7）。
//!
//! 上层（S8 帧通道、探针）只依赖 `ScreenEncoder`，不直接判断机器有没有
//! 硬件编码器。选择规则：
//! 1. 先尝试 S6 的硬件编码器（NV12 显存直读，CPU 开销最低）；
//! 2. 硬件枚举为空、或类型协商失败时，自动切换到 S7 的软件编码器；
//! 3. 两条路径都失败才返回错误，并在错误里同时保留硬/软件两侧的原因。
//!
//! 降级只发生一次（构造时）。运行中如果硬件编码器出错，应由上层重建整条
//! 采集链路，而不是在本模块内部热切换——设备、纹理尺寸和编码器状态是
//! 一体的，热切换容易把半帧送进新编码器。
#![allow(unsafe_code)]

use std::time::Duration;

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};

use super::mf_encoder::{EncodedPacket, MfEncoderConfig, MfEncoderError, MfH264Encoder};
use super::mf_software_encoder::MfSoftwareH264Encoder;

/// 强制走软件编码的环境变量名。
///
/// 取值为 `1` / `true` / `yes`（不区分大小写）时直接跳过硬件编码器。
/// 用于在已知硬件驱动不稳定的机器上做端到端验证，也可作为线上应急开关。
const SOFTWARE_ENCODER_ENV: &str = "SPECTER_SCREEN_SOFTWARE";

/// 强制走硬件编码的环境变量名。
///
/// 只供排障使用：即使编码器命中下面的崩溃名单，也仍然尝试硬件路径。
const HARDWARE_ENCODER_ENV: &str = "SPECTER_SCREEN_HARDWARE";

/// 强制硬件编码器走 NV12 CPU 回读输入的环境变量名。
///
/// 取值为 `1` / `true` / `yes` 时跳过 D3D11 显存零拷贝直通，用于排查特定驱动兼容性。
const CPU_INPUT_ENCODER_ENV: &str = "SPECTER_SCREEN_CPU_INPUT";

/// 强制 AMD/AMF 硬件编码器尝试 D3D11 显存零拷贝直通的诊断环境变量名。
///
/// 默认 AMD/AMF 直接跳到 NV12 回读硬件编码（历史驱动直读会吐出全 0xFF 样本）；
/// 改为 12 层纹理数组 + `SHADER_RESOURCE` 后，设 `1` / `true` / `yes` 可以强制
/// 走直通做真机 A/B 验证。
const AMD_ZERO_COPY_ENV: &str = "SPECTER_SCREEN_AMD_ZERO_COPY";

/// 已知会让宿主进程直接崩溃的硬件编码器名称片段。
///
/// 2026-10-23 曾在本机 AMD 驱动上观测到 `AMDh264Encoder` 首次提交 DXGI
/// surface 时崩溃（`atiumd6a.dll` 内 0xC0000005，Rust 侧无法兜底）。
/// 2026-10-24 按「默认硬件编码」的要求把名单清空：硬件枚举到谁就用谁，
/// 只有在某一具体驱动版本上复现崩溃时，才把对应名称片段重新加回本数组。
///
/// 线上应急开关仍然是 `SPECTER_SCREEN_SOFTWARE=1`（强制软件编码）。
const KNOWN_CRASHING_ENCODER_MARKERS: &[&str] = &[];

/// 判断环境变量文本是否表示「开启」：`1` / `true` / `yes`（忽略大小写）。
///
/// 单独抽成纯函数，方便单元测试覆盖各种写法，不需要真的改进程环境。
fn parse_flag_value(value: &str) -> bool {
    let value = value.trim();
    value.eq_ignore_ascii_case("1")
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("yes")
}

/// 读取布尔型环境变量；变量不存在或取值不认识时一律按关闭处理。
fn env_flag(name: &str) -> bool {
    std::env::var(name).map(|value| parse_flag_value(&value)).unwrap_or(false)
}

/// 判断编码器名称是否命中已知崩溃名单。
///
/// 用「包含」而不是「等于」：不同驱动的友好名可能带厂商后缀，
/// 例如 `AMDh264Encoder (MFT)`。
fn is_known_crashing_encoder(name: &str) -> bool {
    KNOWN_CRASHING_ENCODER_MARKERS.iter().any(|marker| name.contains(marker))
}

/// 判定编码器属于 AMD/AMF 后端时需要匹配的名称片段。
///
/// 驱动友好名没有统一格式：本机观测到 `AMDh264Encoder`，部分驱动会写成
/// `AMF H.264 Encoder`。统一按大写片段匹配，避免大小写差异造成漏判。
const AMF_ENCODER_MARKERS: &[&str] = &["AMD", "AMF"];

/// 判断编码器名称是否属于 AMD/AMF 后端（忽略大小写）。
///
/// 只用于挑选静帧复送窗口：AMF 驱动需要更长的复送上限，其余后端沿用
/// H.264 平衡档。名称里带厂商后缀（如 `AMDh264Encoder (MFT)`）也算命中。
fn is_amf_encoder(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    AMF_ENCODER_MARKERS.iter().any(|marker| upper.contains(marker))
}

/// 屏幕编码器：硬件优先，软件兜底。
pub enum ScreenEncoder {
    /// 硬件编码器（S6）：非 AMD 显卡优先 D3D11 显存纹理零拷贝直通，AMD/AMF 或
    /// 零拷贝探测失败时自动使用 NV12 CPU 回读输入进硬件 MFT。
    Hardware(MfH264Encoder),
    /// 软件编码器（S7）：NV12 回读到 CPU 后编码，兼容没有硬件编码的机器。
    Software(MfSoftwareH264Encoder),
}

impl ScreenEncoder {
    /// 创建编码器：硬件可用就用硬件，否则自动降级到软件。
    ///
    /// 选择顺序：
    /// 1. `SPECTER_SCREEN_SOFTWARE` 为真 → 直接软件；
    /// 2. 未禁用零拷贝且非 AMD/AMF 硬件编码器 → D3D11 显存零拷贝硬件编码；
    /// 3. AMD/AMF 硬件编码器或零拷贝初始化失败 → NV12 CPU 回读硬件编码；
    /// 4. 硬件编码器命中崩溃名单或枚举/协商失败 → 软件编码兜底。
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
    ) -> Result<Self, MfEncoderError> {
        Self::new_with_options(device, context, config, true)
    }

    /// 创建编码器并显式控制是否允许 D3D11 显存零拷贝直通。
    ///
    /// 运行中若零拷贝硬件路径被看门狗判定无输出或输出脏包，上层可传入
    /// `allow_zero_copy = false` 先降级到「NV12 回读硬件编码」，而非直接退回纯软件。
    pub fn new_with_options(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
        allow_zero_copy: bool,
    ) -> Result<Self, MfEncoderError> {
        if env_flag(SOFTWARE_ENCODER_ENV) {
            tracing::info!(
                variable = SOFTWARE_ENCODER_ENV,
                "环境变量要求强制软件编码，跳过硬件编码器"
            );
            return Self::new_software(device, context, config);
        }

        if allow_zero_copy && !env_flag(CPU_INPUT_ENCODER_ENV) {
            match MfH264Encoder::new(device, config) {
                Ok(encoder) => {
                    let name = encoder.encoder_name();
                    if is_known_crashing_encoder(name) && !env_flag(HARDWARE_ENCODER_ENV) {
                        tracing::warn!(
                            encoder = name,
                            "硬件编码器命中已知崩溃名单，改用软件编码器"
                        );
                        drop(encoder);
                        return Self::new_software(device, context, config);
                    }
                    if is_amf_encoder(name) && !env_flag(AMD_ZERO_COPY_ENV) {
                        // 本机 AMD/AMF 驱动直读 DXGI 显存纹理会产出全 0xFF 无效样本，
                        // 直接回落到已验证稳定的 NV12 回读硬件编码路径。
                        tracing::info!(
                            encoder = name,
                            "检测到 AMD/AMF 硬件编码器，自动改用 NV12 回读输入模式"
                        );
                        drop(encoder);
                    } else {
                        if is_amf_encoder(name) {
                            tracing::warn!(
                                encoder = name,
                                variable = AMD_ZERO_COPY_ENV,
                                "诊断开关生效：强制 AMD/AMF 编码器使用显存零拷贝直通"
                            );
                        }
                        tracing::info!(
                            encoder = name,
                            "已启用 D3D11 显存零拷贝直通硬件 H.264 编码"
                        );
                        return Ok(Self::Hardware(encoder));
                    }
                }
                Err(zero_copy_error) => {
                    tracing::debug!(
                        %zero_copy_error,
                        "硬件零拷贝直通初始化失败，尝试 NV12 回读硬件编码"
                    );
                }
            }
        }

        match MfH264Encoder::new_cpu_input(device, context, config) {
            Ok(encoder) => {
                let name = encoder.encoder_name();
                let known_crashing = is_known_crashing_encoder(name);
                if known_crashing && !env_flag(HARDWARE_ENCODER_ENV) {
                    tracing::warn!(encoder = name, "硬件编码器命中已知崩溃名单，改用软件编码器");
                    // 显式释放：不把已知不稳定的 MFT 留在进程里。
                    drop(encoder);
                    return Self::new_software(device, context, config);
                }
                Ok(Self::Hardware(encoder))
            }
            Err(hardware_error) => {
                tracing::warn!(
                    %hardware_error,
                    "硬件 H.264 编码器不可用，改用软件编码器兜底"
                );
                Self::new_software(device, context, config).map_err(|software_error| {
                    MfEncoderError::NoUsableEncoder {
                        last_error: format!("硬件: {hardware_error}；软件: {software_error}"),
                    }
                })
            }
        }
    }

    /// 强制创建软件编码器。
    ///
    /// 只给探针和排障使用：正常业务请用 `new()`，让程序自动选择路径。
    pub fn new_software(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        config: MfEncoderConfig,
    ) -> Result<Self, MfEncoderError> {
        MfSoftwareH264Encoder::new(device, context, config).map(Self::Software)
    }

    /// 当前是否走硬件路径。
    pub fn is_hardware(&self) -> bool {
        matches!(self, Self::Hardware(_))
    }

    /// 当前是否为 D3D11 显存零拷贝直通硬件路径。
    pub fn is_zero_copy_hardware(&self) -> bool {
        matches!(self, Self::Hardware(encoder) if encoder.is_zero_copy())
    }

    /// 当前编码器是否属于 AMD/AMF 后端；软件编码器恒为 false。
    ///
    /// 静帧复送窗口按后端分档（AMF 170 帧、其余 60 帧），切换编码器后
    /// 必须重新查询本方法，避免沿用上一后端的窗口额度。
    pub fn is_amf(&self) -> bool {
        match self {
            Self::Hardware(encoder) => is_amf_encoder(encoder.encoder_name()),
            Self::Software(_) => false,
        }
    }

    /// 编码器上报的名称（硬件驱动名或软件 MFT 名）。
    pub fn encoder_name(&self) -> &str {
        match self {
            Self::Hardware(encoder) => encoder.encoder_name(),
            Self::Software(encoder) => encoder.encoder_name(),
        }
    }

    /// 实际使用的 H.264 Profile 数值。
    pub fn profile(&self) -> u32 {
        match self {
            Self::Hardware(encoder) => encoder.profile(),
            Self::Software(encoder) => encoder.profile(),
        }
    }

    /// 输出类型携带的 SPS/PPS 字节数；为 0 表示参数集随码流内联。
    pub fn sequence_header_len(&self) -> usize {
        match self {
            Self::Hardware(encoder) => encoder.sequence_header_len(),
            Self::Software(encoder) => encoder.sequence_header_len(),
        }
    }

    /// 硬件 CPU 输入缓冲池容量；0 表示每帧新建。
    ///
    /// 软件编码器是同步 MFT，单块缓冲复用没有歧义，固定返回 1。
    pub fn input_buffer_pool(&self) -> usize {
        match self {
            Self::Hardware(encoder) => encoder.input_buffer_pool(),
            Self::Software(_) => 1,
        }
    }

    /// 编码器是否准备好接收下一帧。
    pub fn needs_input(&self) -> bool {
        match self {
            Self::Hardware(encoder) => encoder.needs_input(),
            Self::Software(encoder) => encoder.needs_input(),
        }
    }

    /// 请求下一个提交的帧编码成关键帧。
    pub fn request_keyframe(&mut self) {
        match self {
            Self::Hardware(encoder) => encoder.request_keyframe(),
            Self::Software(encoder) => encoder.request_keyframe(),
        }
    }

    /// 已提交帧数。
    pub fn frames_submitted(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.frames_submitted(),
            Self::Software(encoder) => encoder.frames_submitted(),
        }
    }

    /// 已产出码流段数。
    pub fn packets_emitted(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.packets_emitted(),
            Self::Software(encoder) => encoder.packets_emitted(),
        }
    }

    /// 编码器给出输出事件、但样本为空的次数。
    ///
    /// 硬件路径（AMD VCE 实测）会跳过重复画面；软件同步 MFT 读不到样本时
    /// 同样返回空。两条路径都要如实计入在途量，否则 `in_flight` 会虚高。
    pub fn empty_outputs(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.empty_outputs(),
            Self::Software(encoder) => encoder.empty_outputs(),
        }
    }

    /// 编码器吐出字节但没有 Annex-B 起始码（或长度不足）的次数。
    ///
    /// 这类样本无法封包，已被编码器层丢弃；单独计数是为了把「编码器异常」
    /// 和「编码器正常跳过」分开，便于排查空洞。
    pub fn garbage_outputs(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.garbage_outputs(),
            Self::Software(encoder) => encoder.garbage_outputs(),
        }
    }

    /// 累计 GPU→CPU 回读耗时（硬件与软件路径都会回读）。
    pub fn copy_back_elapsed(&self) -> Duration {
        match self {
            Self::Hardware(encoder) => encoder.copy_back_elapsed(),
            Self::Software(encoder) => encoder.copy_back_elapsed(),
        }
    }

    /// 已完成回读的帧数（硬件与软件路径都会回读）。
    pub fn copy_back_frames(&self) -> u64 {
        match self {
            Self::Hardware(encoder) => encoder.copy_back_frames(),
            Self::Software(encoder) => encoder.copy_back_frames(),
        }
    }

    /// 送一帧 NV12 纹理数组的指定层。
    ///
    /// `subresource_index` 是纹理数组层号（MipLevels=1，即 D3D11 子资源下标）。
    /// `Ok(false)` 表示编码器暂时不收，调用方应保留该帧稍后重试。
    pub fn try_submit(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource_index: u32,
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        match self {
            Self::Hardware(encoder) => {
                encoder.try_submit(texture, subresource_index, timestamp_100ns)
            }
            Self::Software(encoder) => {
                encoder.try_submit(texture, subresource_index, timestamp_100ns)
            }
        }
    }

    /// 编码器已消费完成的帧数（码流段 + 空输出 + 垃圾输出共同对应一次输入完成）。
    pub fn completed_frames(&self) -> u64 {
        self.packets_emitted()
            .saturating_add(self.empty_outputs())
            .saturating_add(self.garbage_outputs())
    }

    /// 已提交但编码器尚未消费完成的帧数（按 FIFO 估算在途量）。
    pub fn in_flight_frames(&self) -> u64 {
        self.frames_submitted().saturating_sub(self.completed_frames())
    }

    /// 直接送一帧 CPU 内存里的 NV12（GDI 兜底路径专用）。
    ///
    /// 硬件编码器只接受 GPU 纹理，因此这里明确报错；调用方在 GDI 路径
    /// 一律使用软件编码器。`Ok(false)` 语义与 [`Self::try_submit`] 相同。
    pub fn try_submit_nv12(
        &mut self,
        nv12: &[u8],
        timestamp_100ns: i64,
    ) -> Result<bool, MfEncoderError> {
        match self {
            Self::Software(encoder) => encoder.try_submit_nv12(nv12, timestamp_100ns),
            Self::Hardware(_) => Err(MfEncoderError::InvalidConfig(
                "硬件编码器不接受 CPU NV12，GDI 路径必须使用软件编码器",
            )),
        }
    }

    /// 取走已编码码流。
    pub fn poll(&mut self, wait: Duration) -> Result<Vec<EncodedPacket>, MfEncoderError> {
        match self {
            Self::Hardware(encoder) => encoder.poll(wait),
            Self::Software(encoder) => encoder.poll(wait),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `1` / `true` / `yes`（含大小写与空白）都应视为开启。
    #[test]
    fn parse_flag_value_accepts_common_truthy_spellings() {
        for value in ["1", "true", "TRUE", " yes ", "Yes"] {
            assert!(parse_flag_value(value), "{value} 应被判定为开启");
        }
    }

    /// 空串、0、其他文本必须按关闭处理，避免误伤硬件路径。
    #[test]
    fn parse_flag_value_rejects_other_values() {
        for value in ["", "0", "false", "on", "yesplease"] {
            assert!(!parse_flag_value(value), "{value} 不应被判定为开启");
        }
    }

    /// AMD/AMF 后端按名称片段识别，其余厂商一律判为 false。
    #[test]
    fn amf_encoder_detection_matches_amd_and_amf_names() {
        assert!(is_amf_encoder("AMDh264Encoder"));
        assert!(is_amf_encoder("AMDh264Encoder (MFT)"));
        assert!(is_amf_encoder("AMF H264 Encoder"));
        assert!(is_amf_encoder("amd amf h264 encoder"));
        assert!(!is_amf_encoder("Microsoft H264 Video Encoder MFT"));
        assert!(!is_amf_encoder("NVIDIA H.264 Encoder MFT"));
        assert!(!is_amf_encoder("Intel Quick Sync H264 Encoder MFT"));
    }

    /// 默认策略是「硬件优先」，因此崩溃名单必须为空：
    /// 任何厂商的硬件编码器（含 AMD）都不再按名称被提前拦下。
    #[test]
    fn known_crashing_encoder_list_is_empty_by_default() {
        assert!(KNOWN_CRASHING_ENCODER_MARKERS.is_empty());
        assert!(!is_known_crashing_encoder("AMDh264Encoder"));
        assert!(!is_known_crashing_encoder("AMDh264Encoder (MFT)"));
        assert!(!is_known_crashing_encoder("NVIDIA H.264 Encoder MFT"));
        assert!(!is_known_crashing_encoder("Microsoft H264 Video Encoder MFT"));
    }
}
