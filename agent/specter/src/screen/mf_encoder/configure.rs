//! Media Foundation H.264 编码器枚举、媒体类型协商与 `ICodecAPI` 配置。
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQualityVsSpeed,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncCommonRealTime,
    CODECAPI_AVEncH264CABACEnable, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVLowLatencyMode, CODECAPI_AVScenarioInfo, ICodecAPI, IMFActivate, IMFAttributes,
    IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFTransform, MF_LOW_LATENCY,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MFMediaType_Video, MFNominalRange_16_235,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4, VariantToUInt32,
};
use windows::core::Interface;

use super::diag::{self, MfDiagOverrides};
use super::{
    ConfiguredEncoder, DEFAULT_GOP_SIZE, H264_PROFILE_HIGH, H264_PROFILE_MAIN,
    MAX_MEDIA_TYPE_CANDIDATES, MfEncoderConfig, MfEncoderError,
};

/// `eAVEncCommonRateControlMode_CBR`：请求固定码率模式。
///
/// 取值来自 Windows SDK `codecapi.h` 的 `eAVEncCommonRateControlMode` 枚举。
/// 本机 RX 580 实测（2580x1080@60 动态全屏画面、6 秒窗口）：AMDh264Encoder
/// 的 MeanBitRate/MaxBitRate 实际生效，2 Mbps → 2.10 Mbps、9.98 Mbps →
/// 9.87 Mbps、20 Mbps → 19.77 Mbps；PeakConstrainedVBR(1)/LowDelayVBR(4)
/// 也能收敛到目标。此前「码率设置无效」的结论是在静止桌面/重复帧下测的：
/// 那种场景本来就没有新画面可编码，码流大小与目标码率无关。
const RATE_CONTROL_CBR: u32 = 0;

/// 码控缓冲区时长，单位毫秒。
///
/// 取值 1 秒：足够平滑帧间码率波动，又不会让首帧积压过多比特。
pub(super) const RATE_CONTROL_BUFFER_MS: u32 = 1000;

/// 每秒毫秒数，用于比特与毫秒之间的换算。
pub(super) const MILLIS_PER_SECOND: u32 = 1000;

/// `CODECAPI_AVEncCommonQualityVsSpeed` 的取值：**0 = 最偏向速度，100 = 最偏向画质**。
///
/// 方向与直觉相反：数值越小越快。本机 RX 580（Polaris VCE）实测，
/// 3440x1440 合成滚动画面、3 秒采样、每档位稳定后的结果：
/// - 0 / 10 → 约 25.7 fps，约 139 Mbps；
/// - 30 / 50 → 约 23.3 fps，约 124 Mbps；
/// - 100    → 约 14.7 fps，约 80 Mbps。
///
/// 1920x1080 在 0 档约 56.3 fps，640x360 在 0 档约 249 fps。
/// 档位呈台阶式（0 与 10 同档），不是连续可调；屏幕共享不需要离线画质，
/// 取最快档把算力换成帧率。
///
/// 上表是 16 ms 推流切片时期的读数：每拍只够交一帧，把编码器真实吞吐
/// 量化压低了。切片改为 4 ms 后，3440x1440 在 0 档实测编码侧 34.8 fps
/// （端到端 30.3 fps），编码器本身足以支撑 30 fps。
const QUALITY_VS_SPEED_FASTEST: u32 = 0;

/// `CODECAPI_AVScenarioInfo` 的「显示远程」场景值，提示驱动走低延迟模式。
///
/// **默认不启用**：本机 RX 580（Polaris VCE，AMDh264Encoder）实测，设置该值后
/// 桌面抓屏输入（3440x1440，3 秒采样）会交出 37/78 到 49/78 条「整块 0xFF +
/// 尾字节 0x80」的垃圾样本，有效码流只有 13.7 fps；不设置同样参数则是
/// 118/118 合法、0 垃圾、39.3 fps。合成画面输入下设置该值不产生垃圾（57.0 fps），
/// 说明是「显示远程场景 × 真实抓屏输入」的驱动组合缺陷。
/// 需要复测其他驱动时用环境变量 `SPECTER_MF_SCENARIO=1` 重新打开。
const SCENARIO_DISPLAY_REMOTING: u32 = 1;

/// 读取编码器友好名称的缓冲区长度（UTF-16 码元）。
const ENCODER_NAME_BUFFER_LEN: usize = 256;

/// 枚举系统中的硬件 H.264 编码器。
pub(crate) fn enumerate_encoders(flags: MFT_ENUM_FLAG) -> Result<Vec<IMFActivate>, MfEncoderError> {
    let register_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut raw_list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;

    // SAFETY: 输出指针都指向本栈变量；返回的数组由 CoTaskMemAlloc 分配。
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&register_info),
            &mut raw_list,
            &mut count,
        )?;
    }

    let mut encoders = Vec::with_capacity(count as usize);
    if !raw_list.is_null() {
        if count > 0 {
            // SAFETY: 按文档，MFTEnumEx 成功时返回 count 个连续元素。
            let slice = unsafe { std::slice::from_raw_parts(raw_list, count as usize) };
            for item in slice {
                // SAFETY: 用 ptr::read 把数组元素的所有权直接移入 Vec。原实现先
                // clone 再只释放数组外壳，数组自带的 COM 引用永远无人 Release，
                // 每次枚举都会泄漏候选编码器的 IMFActivate。
                let activate = unsafe { std::ptr::read(item) };
                if let Some(activate) = activate {
                    encoders.push(activate);
                }
            }
        }
        // SAFETY: 数组由 MF 用 CoTaskMemAlloc 分配，即使 count 为 0 也必须释放；
        // 元素所有权已通过 ptr::read 移走，这里只释放数组内存本身。
        unsafe { CoTaskMemFree(Some(raw_list as *const core::ffi::c_void)) };
    }

    Ok(encoders)
}

/// 读取激活对象的友好名称。
pub(crate) fn activate_name(activate: &IMFActivate) -> String {
    let mut buffer = [0u16; ENCODER_NAME_BUFFER_LEN];
    // SAFETY: 传入的是定长可写切片，长度由 windows crate 转成容量。
    match unsafe { activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, None) } {
        Ok(()) => String::from_utf16_lossy(&buffer).trim_end_matches('\0').to_string(),
        Err(_) => "未知硬件编码器".to_string(),
    }
}

/// 配置单个候选编码器。
///
/// 顺序是硬约束（Spike G/H 实测）：
/// 1. 异步 MFT 先解锁，再设低延迟；
/// 2. 先选输出类型；
/// 3. ICodecAPI 选项必须在 SetOutputType 之前；
/// 4. SetOutputType 之后才能注入 D3D 设备管理器；
/// 5. 最后设输入类型并启动流。
pub(super) fn configure_candidate(
    activate: &IMFActivate,
    device_manager: &IMFDXGIDeviceManager,
    mut config: MfEncoderConfig,
) -> Result<ConfiguredEncoder, MfEncoderError> {
    let encoder_name = activate_name(activate);
    let overrides = diag::load_overrides();
    if let Some(bps) = overrides.bitrate_bps {
        tracing::warn!(encoder = %encoder_name, bitrate_bps = bps, "诊断开关生效：覆盖码控目标码率");
        config.bitrate_bps = bps;
    }

    // SAFETY: activate 由 MFTEnumEx 返回且在本函数内保持存活。
    let mft: IMFTransform = unsafe { activate.ActivateObject()? };
    let attributes: IMFAttributes = unsafe { mft.GetAttributes()? };

    // SAFETY: 属性键是 MF 静态 GUID，GetUINT32 按 UINT32 返回值解释。
    let is_async = unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0);
    if is_async == 1 {
        // 未解锁的异步 MFT 会拒绝 SetOutputType / SetInputType。
        // SAFETY: attributes 属于当前候选编码器，调用期间保持存活。
        unsafe { attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)? };
    }
    if overrides.skip_low_latency {
        tracing::warn!(encoder = %encoder_name, "诊断开关生效：跳过 MF_LOW_LATENCY 与低延迟模式");
    } else if let Err(error) = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) } {
        // 低延迟只是优化项，驱动不支持时照常工作。
        tracing::debug!(encoder = %encoder_name, %error, "编码器不支持 MF_LOW_LATENCY");
    }

    // ICodecAPI 是可选接口；没有它就只能用媒体类型里的默认参数。
    let codec_api: Option<ICodecAPI> = mft.cast().ok();
    if codec_api.is_none() {
        tracing::warn!(encoder = %encoder_name, "编码器未实现 ICodecAPI，码率与低延迟参数可能不生效");
    }

    // 先构造输出媒体类型，但暂不 SetOutputType。
    let output_type = select_output_type(&mft, &config)?;

    // 这些选项必须在 SetOutputType 之前写入。
    apply_codec_options(codec_api.as_ref(), &config, &encoder_name, &overrides);
    diag::log_codec_readback(codec_api.as_ref(), &encoder_name, "类型协商前");
    if overrides.dump_codec_api {
        diag::log_codec_api_support(codec_api.as_ref(), &encoder_name);
    }

    // 先试 High（压缩效率更好），失败回退 Main（兼容性最好）。
    // SAFETY: output_type 与 mft 都由本次配置持有，属性键为 MF 静态 GUID。
    let profile = if let Some(forced) = overrides.forced_profile {
        unsafe {
            output_type.SetUINT32(&MF_MT_MPEG2_PROFILE, forced)?;
            mft.SetOutputType(0, &output_type, 0)?;
        }
        tracing::warn!(encoder = %encoder_name, profile = forced, "诊断开关生效：强制 Profile");
        forced
    } else {
        let high_result = unsafe {
            output_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_HIGH)
                .and_then(|()| mft.SetOutputType(0, &output_type, 0))
        };
        match high_result {
            Ok(()) => H264_PROFILE_HIGH,
            Err(high_error) => {
                tracing::debug!(
                    encoder = %encoder_name,
                    %high_error,
                    "High Profile 不被接受，回退 Main Profile"
                );
                unsafe {
                    output_type.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_MAIN)?;
                    mft.SetOutputType(0, &output_type, 0)?;
                }
                H264_PROFILE_MAIN
            }
        }
    };

    // 设备管理器必须在输入类型之前注入；MFT 会持有它的引用。
    if overrides.skip_d3d_manager {
        tracing::warn!(encoder = %encoder_name, "诊断开关生效：跳过 MFT_MESSAGE_SET_D3D_MANAGER");
    } else {
        // SAFETY: device_manager 由调用方在编码器生命周期内保活。
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, device_manager.as_raw() as usize)?;
        }
    }

    let input_type = select_input_type(&mft, &config)?;
    // SAFETY: 流编号与媒体类型都来自编码器自身。
    unsafe { mft.SetInputType(0, &input_type, 0)? };

    diag::log_codec_readback(codec_api.as_ref(), &encoder_name, "类型协商后");

    // 输出流信息决定我们要不要自己准备样本缓冲区。
    let stream_info = unsafe { mft.GetOutputStreamInfo(0)? };
    let driver_provides_samples =
        stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
    let output_provides_samples = driver_provides_samples && !overrides.force_client_buffer;
    let fallback_buffer_size =
        ((config.width as u64) * (config.height as u64) * 3 / 2).min(u32::MAX as u64) as u32;
    let output_buffer_size =
        if stream_info.cbSize != 0 { stream_info.cbSize } else { fallback_buffer_size };

    tracing::debug!(
        encoder = %encoder_name,
        is_async,
        provides_samples = output_provides_samples,
        buffer_size = output_buffer_size,
        output_stream_flags = stream_info.dwFlags,
        "编码器类型协商完成"
    );
    // 有些驱动把 SPS/PPS 放在输出类型的属性里，提前取出来备用。
    let sequence_header = read_sequence_header(&output_type);

    // 注意：这里绝不能发 MFT_MESSAGE_COMMAND_FLUSH；Spike G 实测会导致
    // 预热阶段连续 0x8000FFFF。
    // SAFETY: 两条消息的 wParam 必须为 0，编码器此时已完成类型协商。
    unsafe {
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }

    // 硬件编码器按规范是异步 MFT，必须能拿到事件生成器。
    let events: IMFMediaEventGenerator = mft.cast()?;

    Ok(ConfiguredEncoder {
        mft,
        codec_api,
        events,
        output_provides_samples,
        output_buffer_size,
        sequence_header,
        encoder_name,
        profile,
    })
}

/// 从编码器的输出类型里选一个 H.264 类型，并写入目标参数。
fn select_output_type(
    mft: &IMFTransform,
    config: &MfEncoderConfig,
) -> Result<IMFMediaType, MfEncoderError> {
    for index in 0..MAX_MEDIA_TYPE_CANDIDATES {
        // 越界会返回错误，当作「枚举结束」处理。
        // SAFETY: 索引从 0 递增，失败的索引不会被继续使用。
        let Ok(media_type) = (unsafe { mft.GetOutputAvailableType(0, index) }) else {
            break;
        };
        let subtype = unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        if subtype != MFVideoFormat_H264 {
            continue;
        }

        // SAFETY: 属性键都是 MF 定义的静态 GUID，类型来自编码器自身。
        unsafe {
            media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(config.width, config.height))?;
            media_type.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(config.fps, 1))?;
            media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_pair(1, 1))?;
            media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            media_type.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)?;
        }
        return Ok(media_type);
    }

    Err(MfEncoderError::H264OutputUnsupported)
}

/// 从编码器的输入类型里选 NV12，并声明 BT.709 有限范围。
fn select_input_type(
    mft: &IMFTransform,
    config: &MfEncoderConfig,
) -> Result<IMFMediaType, MfEncoderError> {
    for index in 0..MAX_MEDIA_TYPE_CANDIDATES {
        // SAFETY: 同 select_output_type，越界即结束。
        let Ok(media_type) = (unsafe { mft.GetInputAvailableType(0, index) }) else {
            break;
        };
        let subtype = unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        if subtype != MFVideoFormat_NV12 {
            continue;
        }

        // 色彩声明必须与 Nv12Converter 的输出一致，否则 master 侧会偏色。
        // SAFETY: 属性键静态有效，媒体类型对象归本函数所有。
        unsafe {
            media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(config.width, config.height))?;
            media_type.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(config.fps, 1))?;
            media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            media_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            media_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            media_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            media_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        }
        return Ok(media_type);
    }

    Err(MfEncoderError::Nv12InputUnsupported)
}

/// 写入 ICodecAPI 高级参数。
///
/// 调用时机必须在 `SetOutputType` 之前：部分驱动在设置输出类型时
/// 就固化了码率控制模式，之后再改会返回 `E_NOTIMPL`。
fn apply_codec_options(
    codec_api: Option<&ICodecAPI>,
    config: &MfEncoderConfig,
    encoder_name: &str,
    overrides: &MfDiagOverrides,
) {
    let Some(api) = codec_api else {
        return;
    };

    // 码控模式必须先写：硬件 MFT 的默认档位是「画质优先」，只写平均码率
    // 不构成上限，实测 3440x1440 会输出 137 Mbps。
    let rate_control_mode = overrides.rate_control_mode.unwrap_or(RATE_CONTROL_CBR);
    if rate_control_mode != RATE_CONTROL_CBR {
        tracing::warn!(encoder = %encoder_name, rate_control_mode, "诊断开关生效：覆盖码控模式");
    }
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonRateControlMode,
        rate_control_mode,
        encoder_name,
        "码控模式(CBR)",
    );
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonMaxBitRate,
        config.bitrate_bps,
        encoder_name,
        "最大码率",
    );
    let buffer_bits = config.bitrate_bps.saturating_mul(RATE_CONTROL_BUFFER_MS) / MILLIS_PER_SECOND;
    set_codec_u32(api, &CODECAPI_AVEncCommonBufferSize, buffer_bits, encoder_name, "码控缓冲");
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonMeanBitRate,
        config.bitrate_bps,
        encoder_name,
        "平均码率",
    );
    let quality_vs_speed = overrides.quality_vs_speed.unwrap_or(QUALITY_VS_SPEED_FASTEST);
    if quality_vs_speed != QUALITY_VS_SPEED_FASTEST {
        tracing::warn!(encoder = %encoder_name, quality_vs_speed, "诊断开关生效：覆盖编码速度档位");
    }
    set_codec_u32(
        api,
        &CODECAPI_AVEncCommonQualityVsSpeed,
        quality_vs_speed,
        encoder_name,
        "编码速度档位",
    );
    // 实时模式只接受 VT_BOOL，部分 MFT 会拒绝 UI4。
    let real_time = variant_bool(true);
    // SAFETY: GUID 是 MF 静态常量，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVEncCommonRealTime, &real_time) } {
        tracing::debug!(encoder = %encoder_name, %error, "编码器不支持实时模式，继续");
    }
    if !overrides.skip_low_latency {
        set_codec_u32(api, &CODECAPI_AVLowLatencyMode, 1, encoder_name, "低延迟模式");
    }
    set_codec_u32(api, &CODECAPI_AVEncMPVGOPSize, DEFAULT_GOP_SIZE, encoder_name, "GOP 上限");
    if overrides.enable_scenario_info {
        tracing::warn!(encoder = %encoder_name, "诊断开关生效：写入 AVScenarioInfo(显示远程)");
        set_codec_u32(
            api,
            &CODECAPI_AVScenarioInfo,
            SCENARIO_DISPLAY_REMOTING,
            encoder_name,
            "显示远程场景",
        );
    }
    set_codec_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0, encoder_name, "B 帧数量");

    for &(key, label, value) in &overrides.extra_codec_u32 {
        tracing::warn!(encoder = %encoder_name, option = label, value, "诊断开关生效：覆盖编码参数");
        set_codec_u32(api, key, value, encoder_name, label);
    }

    // CABAC 在部分驱动里只接受 VT_BOOL，用 UI4 会被拒绝。
    let value = variant_bool(true);
    // SAFETY: GUID 静态有效，VARIANT 在调用期间存活。
    if let Err(error) = unsafe { api.SetValue(&CODECAPI_AVEncH264CABACEnable, &value) } {
        tracing::debug!(
            encoder = %encoder_name,
            %error,
            "编码器不支持 CABAC 开关，继续"
        );
    }
}

/// 设置一个 UI4 类型的 ICodecAPI 参数；失败只记 debug 日志。
pub(crate) fn set_codec_u32(
    api: &ICodecAPI,
    key: &windows::core::GUID,
    value: u32,
    encoder_name: &str,
    label: &str,
) {
    let variant = variant_u32(value);
    // SAFETY: key 是 MF 静态 GUID，variant 在调用期间有效。
    if let Err(error) = unsafe { api.SetValue(key, &variant) } {
        tracing::debug!(
            encoder = %encoder_name,
            option = label,
            %error,
            "编码器不支持该参数，继续"
        );
    }
}

/// 回读一个 VT_UI4 类型的编码参数；不支持时由调用方决定怎么记。
pub(super) fn read_codec_u32(
    api: &ICodecAPI,
    key: &windows::core::GUID,
) -> windows::core::Result<u32> {
    // SAFETY: key 是 MF 静态 GUID；GetValue 返回拥有所有权的 VARIANT。
    let value = unsafe { api.GetValue(key)? };
    // SAFETY: value 在本行存活，VariantToUInt32 按只读引用解析。
    unsafe { VariantToUInt32(&value) }
}

/// 从输出媒体类型里读取 MPEG 序列头（通常就是 SPS/PPS）。
pub(crate) fn read_sequence_header(media_type: &IMFMediaType) -> Vec<u8> {
    // SAFETY: 只查询属性长度，不涉及外部内存。
    let Ok(size) = (unsafe { media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }) else {
        return Vec::new();
    };
    if size == 0 {
        return Vec::new();
    }

    let mut buffer = vec![0u8; size as usize];
    // SAFETY: 缓冲区长度与 GetBlobSize 返回值一致。
    match unsafe { media_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buffer, None) } {
        Ok(()) => buffer,
        Err(error) => {
            tracing::warn!(%error, "读取 MPEG 序列头失败，关键帧可能缺少 SPS/PPS");
            Vec::new()
        }
    }
}

/// 把两个 32 位值打包成 MF 常用的 64 位属性（高 32 位在前）。
pub(crate) fn pack_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// 构造 VT_UI4 类型的 VARIANT。
pub(crate) fn variant_u32(value: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { ulVal: value },
            }),
        },
    }
}

/// 构造 VT_BOOL 类型的 VARIANT。
pub(crate) fn variant_bool(value: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                // VARIANT_BOOL 用 -1 表示真、0 表示假（不是 1）。
                Anonymous: VARIANT_0_0_0 { boolVal: VARIANT_BOOL(if value { -1 } else { 0 }) },
            }),
        },
    }
}
