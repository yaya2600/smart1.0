//! Media Foundation 输出样本解包与 Annex-B NAL 工具。
#![allow(unsafe_code)]

use windows::Win32::Media::MediaFoundation::{IMFSample, MFSampleExtension_CleanPoint};

use super::diag;
use super::{EncodedPacket, MfEncoderError, PacketOutcome};

/// H.264 NAL 类型：IDR 切片（随机访问帧）。
const NAL_TYPE_IDR: u8 = 5;

/// H.264 NAL 类型：序列参数集 SPS。
const NAL_TYPE_SPS: u8 = 7;

/// H.264 NAL 类型：图像参数集 PPS。
const NAL_TYPE_PPS: u8 = 8;

/// NAL 头里类型字段的掩码，低 5 位。
const NAL_TYPE_MASK: u8 = 0x1F;

/// Annex-B 三字节起始码的长度。
const START_CODE_LEN_3: usize = 3;

/// Annex-B 四字节起始码的长度。
const START_CODE_LEN_4: usize = 4;

/// 把编码器输出的 `IMFSample` 转成一段可发送的 Annex-B 码流。
///
/// 硬件与软件编码器共用：两者取样本内容的方式一致，差别只在样本由谁分配。
/// `sequence_header` 来自输出媒体类型，用于在关键帧缺少 SPS/PPS 时补齐
/// （部分驱动把参数集放在媒体类型里，不随每个 IDR 重复发送）。
pub(crate) fn packet_from_sample(
    sample: &IMFSample,
    sequence_header: &[u8],
    fallback_duration_100ns: i64,
) -> Result<PacketOutcome, MfEncoderError> {
    // SAFETY: sample 来自编码器输出；缓冲区在 Unlock 前保持有效。
    let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
    let mut data_ptr: *mut u8 = std::ptr::null_mut();
    let mut max_len = 0u32;
    let mut current_len = 0u32;
    // SAFETY: 三个输出指针都指向本栈变量，buffer 在 Unlock 前保持有效。
    unsafe {
        buffer.Lock(&mut data_ptr, Some(&mut max_len), Some(&mut current_len))?;
    }
    if data_ptr.is_null() || current_len == 0 {
        // 空样本没有内容，但仍需解锁。
        unsafe { buffer.Unlock()? };
        return Ok(PacketOutcome::Empty);
    }
    // SAFETY: MF 保证 [data_ptr, data_ptr + current_len) 在 Unlock 前可读。
    let data = unsafe { std::slice::from_raw_parts(data_ptr, current_len as usize) }.to_vec();
    unsafe { buffer.Unlock()? };

    // SAFETY: 这三个属性读取都只接受 MF 样本自身的值；缺失时用默认值兜底。
    let timestamp_100ns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
    let duration_100ns = unsafe { sample.GetSampleDuration() }.unwrap_or(fallback_duration_100ns);
    let clean_point = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }
        .map(|value| value != 0)
        .unwrap_or(false);
    let has_idr = contains_nal(&data, NAL_TYPE_IDR);
    let keyframe = clean_point || has_idr;

    // 关键帧必须能独立解码：有些驱动把 SPS/PPS 放在输出类型的
    // MF_MT_MPEG_SEQUENCE_HEADER 里，也有驱动只在首个 IDR 内联一次。
    // 这里补上缓存里缺失的那一类参数集，避免后续强制关键帧缺 SPS。
    let mut data = data;
    if keyframe {
        ensure_parameter_sets(&mut data, sequence_header);
    }

    // 编码器预热阶段偶尔会吐出未初始化的垃圾样本（历史实测：整段除首字节
    // 外全是 0xFF）。没有 Annex-B 起始码的数据任何解码器都无法使用，
    // 直接丢弃，避免污染接收端的参考帧链。
    if !has_annex_b_start_code(&data) {
        diag::log_garbage_sample(sample, &data, keyframe, max_len, current_len, timestamp_100ns);
        return Ok(PacketOutcome::Garbage);
    }

    Ok(PacketOutcome::Packet(EncodedPacket { data, timestamp_100ns, duration_100ns, keyframe }))
}

/// 在关键帧缺少 SPS/PPS 时，从 `sequence_header` 缓存补齐。
pub(crate) fn ensure_parameter_sets(data: &mut Vec<u8>, sequence_header: &[u8]) {
    if sequence_header.is_empty() {
        return;
    }
    let (header_sps, header_pps) = extract_parameter_sets(sequence_header);
    let missing_sps = !contains_nal(data, NAL_TYPE_SPS);
    let missing_pps = !contains_nal(data, NAL_TYPE_PPS);
    let mut prefix = Vec::new();
    if missing_sps && let Some(sps) = header_sps {
        prefix.extend_from_slice(&sps);
    }
    if missing_pps && let Some(pps) = header_pps {
        prefix.extend_from_slice(&pps);
    }
    if !prefix.is_empty() {
        prefix.extend_from_slice(data);
        *data = prefix;
    }
}

/// 从带 SPS/PPS 的关键帧更新缓存，供后续缺少参数集的关键帧补齐。
pub(crate) fn remember_parameter_sets(sequence_header: &mut Vec<u8>, data: &[u8]) {
    let (sps, pps) = extract_parameter_sets(data);
    if let (Some(sps), Some(pps)) = (sps, pps) {
        let mut combined = Vec::with_capacity(sps.len() + pps.len());
        combined.extend_from_slice(&sps);
        combined.extend_from_slice(&pps);
        *sequence_header = combined;
    }
}

/// 扫描 Annex-B 码流里的所有 NAL 单元。
///
/// 返回 `(起始码偏移, NAL 头偏移, NAL 类型)`。
/// 同时识别三字节与四字节起始码，四字节优先，避免把 `00 00 00 01`
/// 误判成从第二个字节开始的三字节起始码。
pub(crate) fn nal_positions(data: &[u8]) -> Vec<(usize, usize, u8)> {
    let mut positions = Vec::new();
    let mut index = 0usize;

    while index + START_CODE_LEN_3 <= data.len() {
        let has_four = index + START_CODE_LEN_4 <= data.len()
            && data[index] == 0
            && data[index + 1] == 0
            && data[index + 2] == 0
            && data[index + 3] == 1;
        let has_three = data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1;

        if has_four {
            let header = index + START_CODE_LEN_4;
            if header < data.len() {
                positions.push((index, header, data[header] & NAL_TYPE_MASK));
            }
            index = header;
        } else if has_three {
            let header = index + START_CODE_LEN_3;
            if header < data.len() {
                positions.push((index, header, data[header] & NAL_TYPE_MASK));
            }
            index = header;
        } else {
            index += 1;
        }
    }

    positions
}

/// 判断数据里是否至少有一个 Annex-B 起始码（三字节或四字节）。
///
/// 四字节起始码 0x00 00 00 01 自身包含三字节模式 0x00 00 01，
/// 因此只需要扫描三字节模式即可，不必单独判断。
pub(crate) fn has_annex_b_start_code(data: &[u8]) -> bool {
    if data.len() < START_CODE_LEN_3 {
        return false;
    }
    // 窗口长度固定为 3，最后一个可比较位置是 len - 3。
    (0..=data.len() - START_CODE_LEN_3)
        .any(|index| data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1)
}

/// 判断码流里是否含指定类型的 NAL。
pub(crate) fn contains_nal(data: &[u8], nal_type: u8) -> bool {
    nal_positions(data).iter().any(|(_, _, found)| *found == nal_type)
}

/// 从一段 Annex-B 数据里分别提取第一个 SPS 和第一个 PPS。
///
/// 返回的字节包含起始码，可以直接拼到 IDR 前面。
pub(crate) fn extract_parameter_sets(data: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let positions = nal_positions(data);
    let mut sps = None;
    let mut pps = None;

    for (order, (start, _, nal_type)) in positions.iter().enumerate() {
        // 每个 NAL 的终点是下一个起始码；最后一个 NAL 一直到数据末尾。
        let end =
            positions.get(order + 1).map(|(next_start, _, _)| *next_start).unwrap_or(data.len());
        if *nal_type == NAL_TYPE_SPS && sps.is_none() {
            sps = Some(data[*start..end].to_vec());
        } else if *nal_type == NAL_TYPE_PPS && pps.is_none() {
            pps = Some(data[*start..end].to_vec());
        }
    }

    (sps, pps)
}

#[cfg(test)]
mod tests {
    use super::super::diag::scenario_info_enabled;
    use super::super::{
        DEFAULT_BITRATE_BPS, MfEncoderConfig, pack_pair, variant_bool, variant_u32,
    };
    use super::*;
    use windows::Win32::System::Variant::{VT_BOOL, VT_UI4};

    #[test]
    fn frame_duration_for_30fps_is_333333() {
        let config = MfEncoderConfig::new(1920, 1080, 30, DEFAULT_BITRATE_BPS);
        assert_eq!(config.frame_duration_100ns(), 333_333);
    }

    #[test]
    fn rejects_odd_frame_size() {
        let config = MfEncoderConfig::new(1921, 1080, 30, DEFAULT_BITRATE_BPS);
        assert!(matches!(config.validate(), Err(MfEncoderError::InvalidConfig(_))));
    }

    #[test]
    fn rejects_zero_fps() {
        let config = MfEncoderConfig::new(1920, 1080, 0, DEFAULT_BITRATE_BPS);
        assert!(matches!(config.validate(), Err(MfEncoderError::InvalidConfig(_))));
    }

    #[test]
    fn variant_u32_carries_value() {
        let variant = variant_u32(7);
        // SAFETY: 我们刚构造的就是 VT_UI4 分支，读取该分支合法。
        unsafe {
            assert_eq!(variant.Anonymous.Anonymous.vt, VT_UI4);
            assert_eq!(variant.Anonymous.Anonymous.Anonymous.ulVal, 7);
        }
    }

    #[test]
    fn variant_bool_uses_minus_one() {
        let variant = variant_bool(true);
        // SAFETY: 我们刚构造的就是 VT_BOOL 分支，读取该分支合法。
        unsafe {
            assert_eq!(variant.Anonymous.Anonymous.vt, VT_BOOL);
            assert_eq!(variant.Anonymous.Anonymous.Anonymous.boolVal.0, -1);
        }
    }

    #[test]
    fn detects_sps_pps_and_idr() {
        // 四字节起始码 + SPS，三字节起始码 + PPS，四字节起始码 + IDR。
        let stream = [0u8, 0, 0, 1, 0x67, 0x01, 0x02, 0, 0, 1, 0x68, 0x03, 0, 0, 0, 1, 0x65, 0x04];
        assert!(contains_nal(&stream, NAL_TYPE_SPS));
        assert!(contains_nal(&stream, NAL_TYPE_PPS));
        assert!(contains_nal(&stream, NAL_TYPE_IDR));
        assert!(!contains_nal(&stream, 1));
    }

    #[test]
    fn four_byte_start_code_is_not_double_counted() {
        let stream = [0u8, 0, 0, 1, 0x65, 0xAA];
        let positions = nal_positions(&stream);
        assert_eq!(positions.len(), 1);
        assert_eq!(positions.first().map(|(start, _, _)| *start), Some(0));
    }

    #[test]
    fn rejects_payload_without_start_code() {
        let garbage = [0x00u8, 0xFF, 0xFF, 0xFF, 0xFF];
        assert!(!has_annex_b_start_code(&garbage));
        assert!(has_annex_b_start_code(&[0, 0, 1, 0x65]));
        assert!(has_annex_b_start_code(&[0, 0, 0, 1, 0x67]));
        // 起始码出现在中间也算合法：编码器可能把 AUD 放在最前面。
        assert!(has_annex_b_start_code(&[0x09, 0x10, 0, 0, 1, 0x65]));
    }

    #[test]
    fn extracts_parameter_sets_with_start_codes() {
        let stream = [0u8, 0, 0, 1, 0x67, 0x11, 0, 0, 1, 0x68, 0x22];
        let (sps, pps) = extract_parameter_sets(&stream);
        assert_eq!(sps.as_deref(), Some(&[0u8, 0, 0, 1, 0x67, 0x11][..]));
        assert_eq!(pps.as_deref(), Some(&[0u8, 0, 1, 0x68, 0x22][..]));
    }

    #[test]
    fn scenario_info_is_off_by_default() {
        use std::ffi::OsStr;
        // 默认路径绝不能写 AVScenarioInfo：这是 RX580 垃圾帧的直接诱因。
        assert!(!scenario_info_enabled(None));
        // 只有显式打开诊断开关才写，供其他驱动做对照测试。
        assert!(scenario_info_enabled(Some(OsStr::new("1"))));
    }

    #[test]
    fn pack_pair_puts_high_word_first() {
        assert_eq!(pack_pair(1920, 1080), (1920u64 << 32) | 1080);
    }

    #[test]
    fn remember_and_ensure_parameter_sets_roundtrip() {
        let sps = [0u8, 0, 0, 1, 0x67, 0x64, 0x00, 0x28];
        let pps = [0u8, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80];
        let mut first = Vec::new();
        first.extend_from_slice(&sps);
        first.extend_from_slice(&pps);
        first.extend_from_slice(&[0u8, 0, 0, 1, 0x65, 0x88]);
        let mut cache = Vec::new();
        remember_parameter_sets(&mut cache, &first);
        assert!(contains_nal(&cache, NAL_TYPE_SPS));
        assert!(contains_nal(&cache, NAL_TYPE_PPS));

        let mut later = vec![0u8, 0, 0, 1, 0x65, 0x88, 0x99];
        ensure_parameter_sets(&mut later, &cache);
        assert!(contains_nal(&later, NAL_TYPE_SPS), "后续关键帧必须补上缓存的 SPS");
        assert!(contains_nal(&later, NAL_TYPE_PPS), "后续关键帧必须补上缓存的 PPS");
        let (got_sps, got_pps) = extract_parameter_sets(&later);
        assert_eq!(got_sps.as_deref(), Some(&sps[..]));
        assert_eq!(got_pps.as_deref(), Some(&pps[..]));
    }
}
