//! Spike F：硬件 H.264 MFT 全链路实测（回答「MF 硬件异步到底能不能解」）。
//! 严格照 FFmpeg libavcodec/mfenc.c 的顺序：
//!   1) MFTEnumEx(HARDWARE) 拿 AMDh264Encoder
//!   2) ActivateObject 激活
//!   3) IMFTransform::GetAttributes() 读 MF_TRANSFORM_ASYNC
//!   4) 设 MF_TRANSFORM_ASYNC_UNLOCK = TRUE（解锁异步锁）
//!   5) QueryInterface(IID_IMFMediaEventGenerator) 拿事件生成器
//!   6) GetOutputAvailableType(0, i) 枚举【编码器自己提供】的输出类型（关键：不能手搓）
//!   7) 挑一个，改码率/帧率后 SetOutputType
//!   8) GetOutputAvailableType 不可用时退回 GetInputAvailableType
//!   9) SetInputType(NV12)
//!  10) ProcessMessage(BEGIN_STREAMING/START_OF_STREAM) + GetOutputStreamInfo
//! 结论：任何一步失败都打印 HRESULT，用于判断硬件路径的真实成本。

use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaEventGenerator, IMFMediaType, IMFTransform,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateMediaType,
    MFMediaType_Video, MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_TRANSCODE_ONLY,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_REGISTER_TYPE_INFO,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::GUID;
use windows::core::Interface;

/// MF 视频交错模式：逐行扫描（ryo/ryl 都用 2）。
const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

/// 单帧时长：100ns 为单位，1 秒 = 10000000 个。
const HUNDRED_NANOS_PER_SEC: i64 = 10_000_000;

fn main() {
    println!("=== Spike F: MF 硬件 H.264 编码器全链路实测 ===");
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        println!("[1] CoInitializeEx -> 0x{:08X}", hr.0 as u32);
        if let Err(e) = MFStartup(MF_VERSION, 0) {
            println!("[FATAL] MFStartup 0x{:08X}", e.code().0 as u32);
            return;
        }
        println!("[2] MFStartup -> OK");

        // ---- 步骤 3：枚举硬件 MFT ----
        let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        let info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let hr = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER | MFT_ENUM_FLAG_TRANSCODE_ONLY,
            None,
            Some(&info),
            &mut ptr,
            &mut count,
        );
        let hr_c = hr_code(hr);
        println!("[3] MFTEnumEx(HARDWARE) -> 0x{:08X}, count={}", hr_c, count);
        if hr_c != 0 || count == 0 || ptr.is_null() {
            println!("[STOP] 没有硬件 H.264 编码器 MFT");
            let _ = MFShutdown();
            return;
        }

        let acts = std::slice::from_raw_parts(ptr, count as usize);
        let act = match acts[0].as_ref() {
            Some(a) => a,
            None => {
                println!("[STOP] acts[0] 为空");
                let _ = MFShutdown();
                return;
            }
        };

        // ---- 步骤 4：激活 ----
        let mft: IMFTransform = match act.ActivateObject() {
            Ok(m) => {
                println!("[4] ActivateObject -> OK");
                m
            }
            Err(e) => {
                println!("[STOP] ActivateObject 0x{:08X}", e.code().0 as u32);
                let _ = MFShutdown();
                return;
            }
        };

        // ---- 步骤 5：读异步属性 ----
        let attrs: IMFAttributes = match mft.GetAttributes() {
            Ok(a) => a,
            Err(e) => {
                println!("[STOP] GetAttributes 0x{:08X}", e.code().0 as u32);
                let _ = MFShutdown();
                return;
            }
        };
        let async_v = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0);
        println!("[5] MF_TRANSFORM_ASYNC = {}", async_v);

        // ---- 步骤 6：解锁异步（FFmpeg mf_unlock_async）----
        if async_v != 0 {
            match attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) {
                Ok(()) => println!("[6] MF_TRANSFORM_ASYNC_UNLOCK=1 -> OK"),
                Err(e) => {
                    println!("[STOP] ASYNC_UNLOCK 0x{:08X}", e.code().0 as u32);
                    let _ = MFShutdown();
                    return;
                }
            }
        } else {
            println!("[6] 非异步 MFT，跳过解锁");
        }

        // ---- 步骤 7：拿事件生成器 ----
        let evgen: IMFMediaEventGenerator = match mft.cast() {
            Ok(g) => {
                println!("[7] QueryInterface(IMFMediaEventGenerator) -> OK");
                g
            }
            Err(e) => {
                println!(
                    "[FAIL] QueryInterface 0x{:08X}（FFmpeg 在此步失败即退出）",
                    e.code().0 as u32
                );
                evgen_dummy()
            }
        };

        // ---- 步骤 8：枚举编码器提供的输出类型（关键！不能手搓）----
        println!("[8] 枚举 GetOutputAvailableType(0, i)：");
        let mut chosen: Option<IMFMediaType> = None;
        for i in 0..24u32 {
            match mft.GetOutputAvailableType(0, i) {
                Ok(t) => {
                    let (w, h) = frame_size(&t);
                    let (num, den) = frame_rate(&t);
                    let br = t.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(0);
                    let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                    println!(
                        "     [{}] {}x{}  {}fps  {}kbps  subtype={}",
                        i,
                        w,
                        h,
                        num / den.max(1),
                        br / 1000,
                        guid_str(&sub)
                    );
                    if chosen.is_none() && w >= 640 && h >= 480 {
                        chosen = Some(t);
                    }
                }
                Err(_) => {
                    println!("     [{}] 枚举结束", i);
                    break;
                }
            }
        }

        let out_type: IMFMediaType = match chosen {
            Some(t) => {
                println!("[9] 选中编码器自带输出类型");
                t
            }
            None => {
                println!("[9] 编码器未提供可用输出类型，尝试自建 H264 类型");
                match MFCreateMediaType() {
                    Ok(t) => t,
                    Err(e) => {
                        println!("[STOP] MFCreateMediaType 0x{:08X}", e.code().0 as u32);
                        let _ = MFShutdown();
                        return;
                    }
                }
            }
        };

        // 改码率到 2 Mbps、帧率 30fps、交错模式逐行
        let _ = out_type.SetUINT32(&MF_MT_AVG_BITRATE, 2_000_000);
        let _ = out_type.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1u64);
        let _ = out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE);

        // ---- 步骤 10：SetOutputType ----
        match mft.SetOutputType(0, &out_type, 0) {
            Ok(()) => println!("[10] SetOutputType -> OK"),
            Err(e) => println!("[FAIL] SetOutputType -> 0x{:08X}", e.code().0 as u32),
        }

        // ---- 步骤 11：协商输入类型 ----
        println!("[11] 枚举 GetInputAvailableType(0, i)：");
        for i in 0..12u32 {
            match mft.GetInputAvailableType(0, i) {
                Ok(t) => {
                    let (w, h) = frame_size(&t);
                    let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                    println!("     [{}] {}x{}  subtype={}", i, w, h, guid_str(&sub));
                }
                Err(_) => {
                    println!("     [{}] 枚举结束", i);
                    break;
                }
            }
        }

        let in_type: IMFMediaType = match MFCreateMediaType() {
            Ok(t) => t,
            Err(e) => {
                println!("[STOP] MFCreateMediaType 0x{:08X}", e.code().0 as u32);
                let _ = MFShutdown();
                return;
            }
        };
        let _ = in_type.SetGUID(&MF_MT_MAJOR_TYPE as *const _, &MFMediaType_Video as *const _);
        let _ = in_type.SetGUID(&MF_MT_SUBTYPE as *const _, &MFVideoFormat_NV12 as *const _);
        let _ = in_type.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080u64);
        let _ = in_type.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1u64);
        let _ = in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE);

        match mft.SetInputType(0, &in_type, 0) {
            Ok(()) => println!("[12] SetInputType(NV12 1080p) -> OK"),
            Err(e) => println!("[FAIL] SetInputType -> 0x{:08X}", e.code().0 as u32),
        }

        // ---- 步骤 13：流控消息 + 输出缓冲信息 ----
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        match mft.GetOutputStreamInfo(0) {
            Ok(si) => println!(
                "[13] GetOutputStreamInfo -> cbSize={} flags=0x{:08X}",
                si.cbSize, si.dwFlags
            ),
            Err(e) => println!("[FAIL] GetOutputStreamInfo 0x{:08X}", e.code().0 as u32),
        }

        // ---- 步骤 14：试等一次事件（验证阻塞 GetEvent 可行）----
        println!("[14] 试等 GetEvent（500ms 内无事件属正常，因为还没 ProcessInput）");
        match evgen.GetEvent(
            windows::Win32::Media::MediaFoundation::MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0),
        ) {
            Ok(ev) => println!("     [14] 收到事件 type={}", ev_type(ev)),
            Err(e) => {
                println!("     [14] GetEvent -> 0x{:08X}（无事件/超时，预期内）", e.code().0 as u32)
            }
        }

        // 帧率对应的单帧时长，仅用于日志
        println!("[info] 30fps 单帧时长 = {} (100ns)", HUNDRED_NANOS_PER_SEC / 30);
        let _ = MFShutdown();
    }
    println!("=== Spike F 结束 ===");
}

/// 探针占位：QueryInterface 失败时给一个不可能使用的空壳（仅让代码编译通过）。
unsafe fn evgen_dummy() -> IMFMediaEventGenerator {
    unsafe { std::mem::zeroed() }
}

/// 把 HRESULT Result 转成 u32 便于打印。
fn hr_code<T>(r: windows::core::Result<T>) -> u32 {
    match r {
        Ok(_) => 0,
        Err(e) => e.code().0 as u32,
    }
}

/// 读 MF_MT_FRAME_SIZE（UINT64 打包，高 32 位宽、低 32 位高）。
fn frame_size(t: &IMFMediaType) -> (u32, u32) {
    unsafe {
        match t.GetUINT64(&MF_MT_FRAME_SIZE) {
            Ok(v) => ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32),
            Err(_) => (0, 0),
        }
    }
}

/// 读 MF_MT_FRAME_RATE（UINT64 打包，高 32 位分子、低 32 位分母）。
fn frame_rate(t: &IMFMediaType) -> (u32, u32) {
    unsafe {
        match t.GetUINT64(&MF_MT_FRAME_RATE) {
            Ok(v) => ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32),
            Err(_) => (0, 1),
        }
    }
}

/// GUID 格式化，便于和注册表 CLSID 对照。
fn guid_str(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

/// 取 IMFMediaEvent 的事件类型（GetType 返回 MF_EVENT_TYPE）。
fn ev_type(ev: windows::Win32::Media::MediaFoundation::IMFMediaEvent) -> u32 {
    use windows::Win32::Media::MediaFoundation::IMFMediaEvent;
    unsafe {
        match ev.GetType() {
            Ok(t) => t,
            Err(_) => u32::MAX,
        }
    }
}
