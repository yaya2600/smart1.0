//! Media Foundation 编码器调试诊断开关（仅 debug / test 构建启用）。
//!
//! 历史背景：排查 AMD Radeon RX 580（AMDh264Encoder）零拷贝与码控行为时
//! 积累了十余个 `SPECTER_MF_*` / `SPECTER_PROBE_*` / `SPECTER_DUMP_*` 诊断
//! 环境变量。集中收口在本模块并用 `cfg(any(test, debug_assertions))` 门控后：
//! - release 载荷零环境变量查询、零诊断字符串、零额外锁定开销；
//! - debug / test 构建仍保留完整的对照实验开关，方便后续排查新驱动。
#![allow(unsafe_code)]

#[cfg(not(any(test, debug_assertions)))]
use windows::Win32::Media::MediaFoundation::{ICodecAPI, IMFMediaBuffer, IMFSample};

/// 默认输入缓冲池容量（4 块 NV12 轮转复用，避免异步 MFT 原地覆写）。
pub(super) const DEFAULT_INPUT_BUFFER_POOL: usize = 4;

/// 编码器配置期的诊断覆盖项；release 构建下恒为全默认空值。
#[derive(Default)]
pub(super) struct MfDiagOverrides {
    pub(super) bitrate_bps: Option<u32>,
    pub(super) skip_low_latency: bool,
    pub(super) dump_codec_api: bool,
    pub(super) forced_profile: Option<u32>,
    pub(super) skip_d3d_manager: bool,
    pub(super) force_client_buffer: bool,
    pub(super) rate_control_mode: Option<u32>,
    pub(super) quality_vs_speed: Option<u32>,
    pub(super) enable_scenario_info: bool,
    pub(super) extra_codec_u32: Vec<(&'static windows::core::GUID, &'static str, u32)>,
}

#[cfg(any(test, debug_assertions))]
mod enabled {
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
        CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality,
        CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
        CODECAPI_AVEncCommonRealTime, CODECAPI_AVEncH264CABACEnable,
        CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
        CODECAPI_AVEncVideoEncodeQP, CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP,
        CODECAPI_AVEncVideoUsage, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFDXGIBuffer,
        IMFMediaBuffer, IMFSample,
    };
    use windows::Win32::System::Variant::{VariantToBoolean, VariantToUInt32};
    use windows::core::Interface;

    use super::super::configure::read_codec_u32;
    use super::super::{H264_PROFILE_HIGH, H264_PROFILE_MAIN};
    use super::{DEFAULT_INPUT_BUFFER_POOL, MfDiagOverrides};

    const INPUT_BUFFER_POOL_ENV: &str = "SPECTER_INPUT_BUFFER_POOL";
    const MAX_INPUT_BUFFER_POOL: usize = 16;
    const PROBE_INPUT_BYTES_ENV: &str = "SPECTER_PROBE_INPUT_BYTES";
    const PROBE_HEAD_BYTES: usize = 32;
    const PROBE_SAMPLE_STRIDE: usize = 977;
    const PROBE_HEAD_ROW_BYTES: usize = 4096;
    const RAW_HEAD_BYTES: usize = 16;

    pub(in super::super) fn scenario_info_enabled(raw: Option<&std::ffi::OsStr>) -> bool {
        raw.is_some()
    }

    pub(in super::super) fn load_overrides() -> MfDiagOverrides {
        let mut overrides = MfDiagOverrides {
            bitrate_bps: std::env::var("SPECTER_MF_BITRATE_BPS")
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .filter(|value| *value > 0),
            skip_low_latency: std::env::var_os("SPECTER_MF_SKIP_LOWLATENCY").is_some(),
            dump_codec_api: std::env::var_os("SPECTER_MF_DUMP_CODECAPI").is_some(),
            forced_profile: std::env::var("SPECTER_MF_PROFILE")
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .filter(|value| *value == H264_PROFILE_HIGH || *value == H264_PROFILE_MAIN),
            skip_d3d_manager: std::env::var_os("SPECTER_MF_SKIP_D3D_MANAGER").is_some(),
            force_client_buffer: std::env::var_os("SPECTER_MF_FORCE_CLIENT_BUFFER").is_some(),
            rate_control_mode: std::env::var("SPECTER_MF_RC_MODE")
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .filter(|value| *value <= 6),
            quality_vs_speed: std::env::var("SPECTER_MF_QVS")
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .filter(|value| *value <= 100),
            enable_scenario_info: scenario_info_enabled(
                std::env::var_os("SPECTER_MF_SCENARIO").as_deref(),
            ),
            extra_codec_u32: Vec::new(),
        };
        for (env_name, key, label) in [
            ("SPECTER_MF_ENCODE_QP", &CODECAPI_AVEncVideoEncodeQP, "固定 QP"),
            ("SPECTER_MF_MIN_QP", &CODECAPI_AVEncVideoMinQP, "最小 QP"),
            ("SPECTER_MF_MAX_QP", &CODECAPI_AVEncVideoMaxQP, "最大 QP"),
            ("SPECTER_MF_QUALITY", &CODECAPI_AVEncCommonQuality, "画质档位"),
            ("SPECTER_MF_USAGE", &CODECAPI_AVEncVideoUsage, "编码用途"),
        ] {
            if let Some(value) =
                std::env::var(env_name).ok().and_then(|raw| raw.trim().parse::<u32>().ok())
            {
                overrides.extra_codec_u32.push((key, label, value));
            }
        }
        overrides
    }

    pub(in super::super) fn input_buffer_pool_size() -> usize {
        let raw = match std::env::var(INPUT_BUFFER_POOL_ENV) {
            Ok(value) => value,
            Err(_) => return DEFAULT_INPUT_BUFFER_POOL,
        };
        match raw.trim().parse::<usize>() {
            Ok(value) if value <= MAX_INPUT_BUFFER_POOL => value,
            Ok(value) => {
                tracing::warn!(
                    value,
                    max = MAX_INPUT_BUFFER_POOL,
                    "输入缓冲池容量超出上限，按上限处理"
                );
                MAX_INPUT_BUFFER_POOL
            }
            Err(error) => {
                tracing::warn!(%error, raw, "输入缓冲池容量解析失败，使用默认值");
                DEFAULT_INPUT_BUFFER_POOL
            }
        }
    }

    pub(in super::super) fn maybe_probe_input_buffer(buffer: &IMFMediaBuffer, sequence: u64) {
        if std::env::var_os(PROBE_INPUT_BYTES_ENV).is_none() {
            return;
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut max_len = 0u32;
        let mut current_len = 0u32;
        if let Err(error) =
            unsafe { buffer.Lock(&mut data, Some(&mut max_len), Some(&mut current_len)) }
        {
            tracing::warn!(%error, sequence, "输入缓冲抽检：Lock 失败");
            return;
        }
        unsafe {
            if data.is_null() || current_len == 0 {
                let _ = buffer.Unlock();
                tracing::warn!(sequence, current_len, max_len, "输入缓冲抽检：空缓冲或空指针");
                return;
            }
            let len = current_len as usize;
            let bytes = std::slice::from_raw_parts(data, len);
            let head_len = len.min(PROBE_HEAD_BYTES);
            let mut head = String::with_capacity(head_len * 2);
            {
                use std::fmt::Write as _;
                for byte in &bytes[..head_len] {
                    let _ = write!(head, "{byte:02x}");
                }
            }
            let mut sampled = 0usize;
            let mut ff_count = 0usize;
            let mut sum = 0u64;
            let mut index = 0usize;
            while index < len {
                let value = bytes[index];
                sampled += 1;
                if value == 0xFF {
                    ff_count += 1;
                }
                sum += u64::from(value);
                index += PROBE_SAMPLE_STRIDE;
            }
            let row_len = len.min(PROBE_HEAD_ROW_BYTES);
            let mut row_sum = 0u64;
            for byte in &bytes[..row_len] {
                row_sum += u64::from(*byte);
            }
            tracing::info!(
                sequence,
                len,
                max_len,
                ff_ratio = ff_count as f64 / sampled as f64,
                mean_byte = sum as f64 / sampled as f64,
                head_row_mean = row_sum as f64 / row_len as f64,
                head = %head,
                "输入缓冲抽检"
            );
            let _ = buffer.Unlock();
        }
    }

    #[derive(Debug)]
    struct RawSampleInfo {
        buffer_count: u32,
        dxgi_backed: bool,
        max_len: usize,
        current_len: usize,
        leading_ff: usize,
        head: [u8; RAW_HEAD_BYTES],
    }

    impl Default for RawSampleInfo {
        fn default() -> Self {
            Self {
                buffer_count: 0,
                dxgi_backed: false,
                max_len: 0,
                current_len: 0,
                leading_ff: 0,
                head: [0u8; RAW_HEAD_BYTES],
            }
        }
    }

    fn inspect_raw_sample(sample: &IMFSample) -> RawSampleInfo {
        let mut info = RawSampleInfo::default();
        let Ok(count) = (unsafe { sample.GetBufferCount() }) else {
            return info;
        };
        info.buffer_count = count;
        for index in 0..count {
            let Ok(raw) = (unsafe { sample.GetBufferByIndex(index) }) else {
                continue;
            };
            if raw.cast::<IMFDXGIBuffer>().is_ok() {
                info.dxgi_backed = true;
            }
            if let Ok(len) = unsafe { raw.GetMaxLength() } {
                info.max_len += len as usize;
            }
            if let Ok(len) = unsafe { raw.GetCurrentLength() } {
                info.current_len += len as usize;
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut lock_max = 0u32;
            let mut lock_current = 0u32;
            if unsafe { raw.Lock(&mut ptr, Some(&mut lock_max), Some(&mut lock_current)) }.is_ok() {
                if !ptr.is_null() && lock_current > 0 {
                    let bytes = unsafe { std::slice::from_raw_parts(ptr, lock_current as usize) };
                    info.leading_ff = bytes.iter().take_while(|byte| **byte == 0xFF).count();
                    let head_len = bytes.len().min(RAW_HEAD_BYTES);
                    info.head[..head_len].copy_from_slice(&bytes[..head_len]);
                }
                let _ = unsafe { raw.Unlock() };
            }
        }
        info
    }

    pub(in super::super) fn log_garbage_sample(
        sample: &IMFSample,
        data: &[u8],
        keyframe: bool,
        max_len: u32,
        current_len: u32,
        timestamp_100ns: i64,
    ) {
        let leading_ff = data.iter().take_while(|byte| **byte == 0xFF).count();
        let trailing_ff = data.iter().rev().take_while(|byte| **byte == 0xFF).count();
        let first_sc = (0..data.len().saturating_sub(2))
            .find(|index| data[*index] == 0 && data[*index + 1] == 0 && data[*index + 2] == 1);
        let tail_start = data.len().saturating_sub(16);
        let raw = inspect_raw_sample(sample);
        if let Some(dir) = std::env::var_os("SPECTER_DUMP_GARBAGE_DIR") {
            static DUMP_SEQ: std::sync::atomic::AtomicUsize =
                std::sync::atomic::AtomicUsize::new(0);
            let seq = DUMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if seq < 4 {
                let path = std::path::PathBuf::from(dir).join(format!("garbage-{seq}.bin"));
                let _ = std::fs::write(&path, data);
            }
        }
        tracing::debug!(
            bytes = data.len(),
            keyframe,
            leading_ff,
            trailing_ff,
            first_sc,
            contiguous_max_len = max_len,
            contiguous_len = current_len,
            raw_buffers = raw.buffer_count,
            raw_dxgi = raw.dxgi_backed,
            raw_max_len = raw.max_len,
            raw_len = raw.current_len,
            raw_leading_ff = raw.leading_ff,
            raw_head = format_args!("{:02X?}", raw.head),
            timestamp_100ns,
            head = format_args!("{:02X?}", &data[..data.len().min(24)]),
            tail = format_args!("{:02X?}", &data[tail_start..]),
            "编码输出缺少 Annex-B 起始码，丢弃该段"
        );
    }

    fn read_codec_bool(api: &ICodecAPI, key: &windows::core::GUID) -> windows::core::Result<bool> {
        let value = unsafe { api.GetValue(key)? };
        unsafe { VariantToBoolean(&value) }.map(|flag| flag.as_bool())
    }

    pub(in super::super) fn log_codec_api_support(api: Option<&ICodecAPI>, encoder_name: &str) {
        let Some(api) = api else {
            return;
        };
        let keys: [(&str, &windows::core::GUID); 15] = [
            ("RateControlMode", &CODECAPI_AVEncCommonRateControlMode),
            ("MeanBitRate", &CODECAPI_AVEncCommonMeanBitRate),
            ("MaxBitRate", &CODECAPI_AVEncCommonMaxBitRate),
            ("BufferSize", &CODECAPI_AVEncCommonBufferSize),
            ("Quality", &CODECAPI_AVEncCommonQuality),
            ("QualityVsSpeed", &CODECAPI_AVEncCommonQualityVsSpeed),
            ("RealTime", &CODECAPI_AVEncCommonRealTime),
            ("LowLatency", &CODECAPI_AVLowLatencyMode),
            ("GOPSize", &CODECAPI_AVEncMPVGOPSize),
            ("BFrames", &CODECAPI_AVEncMPVDefaultBPictureCount),
            ("CABAC", &CODECAPI_AVEncH264CABACEnable),
            ("EncodeQP", &CODECAPI_AVEncVideoEncodeQP),
            ("MinQP", &CODECAPI_AVEncVideoMinQP),
            ("MaxQP", &CODECAPI_AVEncVideoMaxQP),
            ("Usage", &CODECAPI_AVEncVideoUsage),
        ];
        for (name, key) in keys {
            let supported = unsafe { api.IsSupported(key) }.is_ok();
            let modifiable = unsafe { api.IsModifiable(key) }.is_ok();
            let range = if supported {
                let mut min = Default::default();
                let mut max = Default::default();
                let mut step = Default::default();
                if unsafe { api.GetParameterRange(key, &mut min, &mut max, &mut step) }.is_ok() {
                    format!(
                        "{:?}..={:?} step {:?}",
                        unsafe { VariantToUInt32(&min) }.ok(),
                        unsafe { VariantToUInt32(&max) }.ok(),
                        unsafe { VariantToUInt32(&step) }.ok(),
                    )
                } else {
                    "no-range".to_string()
                }
            } else {
                "-".to_string()
            };
            let current = read_codec_u32(api, key).ok();
            tracing::info!(
                encoder = %encoder_name,
                param = name,
                supported,
                modifiable,
                ?current,
                range = %range,
                "ICodecAPI 能力"
            );
        }
    }

    pub(in super::super) fn log_codec_readback(
        api: Option<&ICodecAPI>,
        encoder_name: &str,
        stage: &str,
    ) {
        let Some(api) = api else {
            return;
        };
        let rc_mode = read_codec_u32(api, &CODECAPI_AVEncCommonRateControlMode).ok();
        let mean_bps = read_codec_u32(api, &CODECAPI_AVEncCommonMeanBitRate).ok();
        let max_bps = read_codec_u32(api, &CODECAPI_AVEncCommonMaxBitRate).ok();
        let buf_bits = read_codec_u32(api, &CODECAPI_AVEncCommonBufferSize).ok();
        let qvs = read_codec_u32(api, &CODECAPI_AVEncCommonQualityVsSpeed).ok();
        let low_latency = read_codec_u32(api, &CODECAPI_AVLowLatencyMode).ok();
        let real_time = read_codec_bool(api, &CODECAPI_AVEncCommonRealTime).ok();
        let gop = read_codec_u32(api, &CODECAPI_AVEncMPVGOPSize).ok();
        let b_frames = read_codec_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount).ok();
        tracing::debug!(
            encoder = %encoder_name,
            stage,
            ?rc_mode,
            ?mean_bps,
            ?max_bps,
            ?buf_bits,
            ?qvs,
            ?low_latency,
            ?real_time,
            ?gop,
            ?b_frames,
            "硬件编码器参数回读"
        );
    }
}

#[cfg(test)]
pub(super) use enabled::scenario_info_enabled;
#[cfg(any(test, debug_assertions))]
pub(super) use enabled::{
    input_buffer_pool_size, load_overrides, log_codec_api_support, log_codec_readback,
    log_garbage_sample, maybe_probe_input_buffer,
};

#[cfg(not(any(test, debug_assertions)))]
pub(super) fn load_overrides() -> MfDiagOverrides {
    MfDiagOverrides::default()
}

#[cfg(not(any(test, debug_assertions)))]
pub(super) fn input_buffer_pool_size() -> usize {
    DEFAULT_INPUT_BUFFER_POOL
}

#[cfg(not(any(test, debug_assertions)))]
pub(super) fn maybe_probe_input_buffer(_buffer: &IMFMediaBuffer, _sequence: u64) {}

#[cfg(not(any(test, debug_assertions)))]
pub(super) fn log_garbage_sample(
    _sample: &IMFSample,
    data: &[u8],
    keyframe: bool,
    _max_len: u32,
    _current_len: u32,
    timestamp_100ns: i64,
) {
    tracing::debug!(
        bytes = data.len(),
        keyframe,
        timestamp_100ns,
        "编码输出缺少 Annex-B 起始码，丢弃该段"
    );
}

#[cfg(not(any(test, debug_assertions)))]
pub(super) fn log_codec_api_support(_api: Option<&ICodecAPI>, _encoder_name: &str) {}

#[cfg(not(any(test, debug_assertions)))]
pub(super) fn log_codec_readback(_api: Option<&ICodecAPI>, _encoder_name: &str, _stage: &str) {}
