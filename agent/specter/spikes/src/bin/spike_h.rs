// 探针代码统一允许 unsafe 函数内的隐式 unsafe 调用，避免告警噪声淹没结果。
#![allow(unsafe_op_in_unsafe_fn)]

// Spike H：验证 ID3D11VideoProcessor 在 GPU 内把 BGRA 转成 NV12，
// 再把 NV12 纹理直接交给 MF 硬件 H.264 编码器（全程不经过 CPU 可读内存）。
// 临时探针：结论写入 docs/SCREEN-ENCODER-RESEARCH.md 后与整个 spikes 目录一并删除。

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HMODULE, TRUE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CAPS, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Resource, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::core::Interface;

// 采集分辨率固定 1080p，与阶段一目标一致。
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
// 目标帧率；MF 的时间单位是 100 纳秒。
const FPS: u32 = 30;
const FRAME_DURATION_100NS: i64 = 10_000_000 / FPS as i64;
// 正确性验证送 30 帧，够覆盖编码器内部 3~4 帧流水线延迟。
const CORRECTNESS_FRAMES: u32 = 30;
// 吞吐基准收满 120 段码流后停止。
const BENCH_OUTPUTS: u32 = 120;
// 吞吐基准最多送 150 帧，多出的 30 帧是流水线余量。
const BENCH_SEND_MAX: u32 = 150;
// Blt 单独计时 200 次，取平均值。
const BLT_ONLY_ITERATIONS: u32 = 200;
// 单项探针的兜底超时，避免硬件异常时永久挂住。
const PROBE_TIMEOUT_SECONDS: u64 = 30;

fn hr_text(e: &windows::core::Error) -> String {
    format!("0x{:08X} {}", e.code().0 as u32, e.message())
}

fn main() {
    unsafe {
        if let Err(e) = run() {
            println!("[FATAL] {}", hr_text(&e));
        }
        let _ = MFShutdown();
    }
}

unsafe fn run() -> windows::core::Result<()> {
    MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    println!("[1] MFStartup OK");

    // ---- D3D11 设备：必须带 BGRA_SUPPORT，否则视频处理器无法接受 BGRA 输入 ----
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let mut level = D3D_FEATURE_LEVEL_11_0;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE(std::ptr::null_mut()),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
        D3D11_SDK_VERSION,
        Some(&mut device),
        Some(&mut level),
        Some(&mut context),
    )?;
    let device = device.unwrap();
    let context = context.unwrap();
    println!("[2] D3D11CreateDevice OK, feature level 0x{:X}", level.0);

    let video_device: ID3D11VideoDevice = device.cast()?;
    let video_context: ID3D11VideoContext = context.cast()?;
    println!("[3] QueryInterface(ID3D11VideoDevice / ID3D11VideoContext) OK");

    // ---- 视频处理器：输入输出同尺寸、同帧率、逐行扫描 ----
    let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL { Numerator: FPS, Denominator: 1 },
        InputWidth: WIDTH,
        InputHeight: HEIGHT,
        OutputFrameRate: DXGI_RATIONAL { Numerator: FPS, Denominator: 1 },
        OutputWidth: WIDTH,
        OutputHeight: HEIGHT,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    };
    let enumerator: ID3D11VideoProcessorEnumerator =
        video_device.CreateVideoProcessorEnumerator(&content)?;
    let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
    enumerator.GetVideoProcessorCaps(&mut caps)?;
    println!(
        "[4] 视频处理器枚举 OK：处理器数={} 输入格式数={} 输出格式数={} 特性=0x{:X}",
        caps.RateConversionCapsCount, caps.MaxInputStreams, caps.MaxStreamStates, caps.FeatureCaps
    );

    let in_support = enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)?;
    let out_support = enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_NV12)?;
    // D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT = 1，OUTPUT = 2。
    println!("[5] 格式支持：BGRA 输入={} NV12 输出={}", in_support & 1 != 0, out_support & 2 != 0);

    let processor: ID3D11VideoProcessor = video_device.CreateVideoProcessor(&enumerator, 0)?;
    println!("[6] CreateVideoProcessor OK");

    // ---- 两张纹理：BGRA（模拟 DXGI 抓屏输出）与 NV12（编码器输入） ----
    let bgra = create_texture(
        &device,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
    )?;
    let nv12 = create_texture(&device, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0 as u32)?;
    println!("[7] BGRA / NV12 纹理创建 OK");

    // 输入视图：描述 BGRA 纹理的 2D 切片。
    let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
        },
    };
    let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
    video_device.CreateVideoProcessorInputView(&bgra, &enumerator, &in_desc, Some(&mut in_view))?;
    let in_view = in_view.unwrap();

    // 输出视图：描述 NV12 纹理。
    let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
        },
    };
    let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
    video_device.CreateVideoProcessorOutputView(
        &nv12,
        &enumerator,
        &out_desc,
        Some(&mut out_view),
    )?;
    let out_view = out_view.unwrap();
    println!("[8] 输入/输出视图创建 OK");

    // 告诉处理器输入是逐行扫描的整帧。
    video_context.VideoProcessorSetStreamFrameFormat(
        &processor,
        0,
        D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    );

    // ---- 第一帧：填 BGRA、转换、回读 NV12 验证真的转换了 ----
    fill_bgra(&context, &bgra, 0)?;
    do_blt(&video_context, &processor, &in_view, &out_view)?;
    let (y_min, y_max, y_mean, u_mean, v_mean) = readback_nv12(&device, &context, &nv12)?;
    println!(
        "[9] NV12 回读：Y min={} max={} mean={:.1}，U mean={:.1}，V mean={:.1}",
        y_min, y_max, y_mean, u_mean, v_mean
    );
    if y_max > y_min && (100.0..=160.0).contains(&u_mean) && (100.0..=160.0).contains(&v_mean) {
        println!("[9] 判定：GPU 内 BGRA→NV12 转换成功（亮度有梯度、色度接近中性）");
    } else {
        println!("[9] 判定：转换结果可疑，后续数据不可信");
    }

    // ---- Blt 单项吞吐：GPU 完成事件计时，排除 CPU 提交的假象 ----
    let mut query: Option<ID3D11Query> = None;
    device.CreateQuery(
        &D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 },
        Some(&mut query),
    )?;
    let query = query.unwrap();
    let start = Instant::now();
    for i in 0..BLT_ONLY_ITERATIONS {
        do_blt(&video_context, &processor, &in_view, &out_view)?;
        context.End(&query);
        wait_gpu(&context, &query)?;
        // 每 20 帧换一次输入内容，避免驱动做相同帧优化。
        if i % 20 == 0 {
            fill_bgra(&context, &bgra, i)?;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "[10] Blt 单项：{} 次耗时 {:?}，平均 {:.3} ms/帧（含 GPU 完成等待）",
        BLT_ONLY_ITERATIONS,
        elapsed,
        elapsed.as_secs_f64() * 1000.0 / BLT_ONLY_ITERATIONS as f64
    );

    // ---- 接 MF 硬件编码器，验证 Blt 输出的 NV12 纹理可零拷贝编码 ----
    let mut token: u32 = 0;
    let mut manager: Option<IMFDXGIDeviceManager> = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.unwrap();
    manager.ResetDevice(&device, token)?;
    println!("[11] MFCreateDXGIDeviceManager + ResetDevice OK, token={}", token);

    let reg = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE,
        None,
        Some(&reg),
        &mut activates,
        &mut count,
    )?;
    println!("[12] 硬件 H.264 编码器数量 = {}", count);
    if count == 0 {
        return Ok(());
    }
    let list = std::slice::from_raw_parts(activates, count as usize);
    let activate = list[0].as_ref().unwrap();

    let stream = encode_test(
        activate,
        &device,
        &context,
        &manager,
        &nv12,
        &bgra,
        &video_context,
        &processor,
        &in_view,
        &out_view,
    )?;

    // 整段码流落盘，便于用外部播放器复核。
    std::fs::write(r"D:\claude\_spike_h.h264", &stream).ok();
    decode_check(&stream)?;

    Ok(())
}

// 创建一张默认用途的 2D 纹理；BindFlags 由调用方给。
unsafe fn create_texture(
    device: &ID3D11Device,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    bind: u32,
) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: WIDTH,
        Height: HEIGHT,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    Ok(tex.unwrap())
}

// 用 CPU 填充 BGRA 纹理，模拟 DXGI Desktop Duplication 每帧得到的新画面。
// 真实采集时这步由 GPU 完成，本探针只关心后续转换与编码的开销。
unsafe fn fill_bgra(
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    index: u32,
) -> windows::core::Result<()> {
    let res: ID3D11Resource = tex.cast()?;
    let mut data = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    let base = (index % 32) as usize * 8;
    for y in 0..HEIGHT as usize {
        for x in 0..WIDTH as usize {
            let i = (y * WIDTH as usize + x) * 4;
            // BGRA：蓝、绿、红、透明度。做成斜向渐变，亮度覆盖完整范围。
            let v = ((x + y + base) & 0xFF) as u8;
            data[i] = v;
            data[i + 1] = v;
            data[i + 2] = v;
            data[i + 3] = 255;
        }
    }
    context.UpdateSubresource(
        &res,
        0,
        None,
        data.as_ptr() as *const _,
        WIDTH * 4,
        WIDTH * HEIGHT * 4,
    );
    Ok(())
}

// 一次 GPU 内颜色转换：BGRA 纹理 -> NV12 纹理。
unsafe fn do_blt(
    video_context: &ID3D11VideoContext,
    processor: &ID3D11VideoProcessor,
    in_view: &ID3D11VideoProcessorInputView,
    out_view: &ID3D11VideoProcessorOutputView,
) -> windows::core::Result<()> {
    // ManuallyDrop：流结构里的输入视图是借用语义，不能在这里释放。
    let mut stream = D3D11_VIDEO_PROCESSOR_STREAM::default();
    stream.Enable = TRUE;
    stream.OutputIndex = 0;
    stream.InputFrameOrField = 0;
    stream.pInputSurface = ManuallyDrop::new(Some(in_view.clone()));
    video_context.VideoProcessorBlt(processor, out_view, 0, &[stream])?;
    Ok(())
}

// 等待 GPU 完成一个事件查询；超时返回错误，避免驱动异常时死等。
unsafe fn wait_gpu(
    context: &ID3D11DeviceContext,
    query: &ID3D11Query,
) -> windows::core::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECONDS);
    while context.GetData(query, None, 0, 0).is_err() {
        if Instant::now() > deadline {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
        }
        std::hint::spin_loop();
    }
    Ok(())
}

// 把 NV12 纹理拷到可读的暂存纹理并读取统计值。
// 这是探针专用的验证手段；生产链路不做这次回读。
unsafe fn readback_nv12(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    nv12: &ID3D11Texture2D,
) -> windows::core::Result<(u8, u8, f64, f64, f64)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: WIDTH,
        Height: HEIGHT,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, None, Some(&mut staging))?;
    let staging = staging.unwrap();
    let dst: ID3D11Resource = staging.cast()?;
    let src: ID3D11Resource = nv12.cast()?;
    context.CopyResource(&dst, &src);

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

    let pitch = mapped.RowPitch as usize;
    let y_plane = mapped.pData as *const u8;
    let mut y_min = 255u8;
    let mut y_max = 0u8;
    let mut y_sum = 0u64;
    for y in 0..HEIGHT as usize {
        for x in 0..WIDTH as usize {
            let v = *y_plane.add(y * pitch + x);
            y_min = y_min.min(v);
            y_max = y_max.max(v);
            y_sum += v as u64;
        }
    }
    let y_mean = y_sum as f64 / (WIDTH as f64 * HEIGHT as f64);

    let uv_plane = y_plane.add(pitch * HEIGHT as usize);
    let mut u_sum = 0u64;
    let mut v_sum = 0u64;
    for y in 0..(HEIGHT as usize / 2) {
        for x in 0..(WIDTH as usize / 2) {
            u_sum += *uv_plane.add(y * pitch + x * 2) as u64;
            v_sum += *uv_plane.add(y * pitch + x * 2 + 1) as u64;
        }
    }
    let chroma_count = (WIDTH as f64 * HEIGHT as f64) / 4.0;
    let u_mean = u_sum as f64 / chroma_count;
    let v_mean = v_sum as f64 / chroma_count;

    context.Unmap(&staging, 0);
    Ok((y_min, y_max, y_mean, u_mean, v_mean))
}

// 完整链路：BGRA 填充 -> GPU 转换 -> NV12 纹理 -> MF 硬件编码器。
unsafe fn encode_test(
    activate: &IMFActivate,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    manager: &IMFDXGIDeviceManager,
    nv12: &ID3D11Texture2D,
    bgra: &ID3D11Texture2D,
    video_context: &ID3D11VideoContext,
    processor: &ID3D11VideoProcessor,
    in_view: &ID3D11VideoProcessorInputView,
    out_view: &ID3D11VideoProcessorOutputView,
) -> windows::core::Result<Vec<u8>> {
    let mft: IMFTransform = activate.ActivateObject()?;
    let attrs: IMFAttributes = mft.GetAttributes()?;
    let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0);
    println!("[13] 编码器 async={}", is_async);
    if is_async == 1 {
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
    }
    let events: IMFMediaEventGenerator = mft.cast()?;

    // 顺序不能换：先设输出类型，才能枚举输入类型。
    let out_type = mft.GetOutputAvailableType(0, 0)?;
    mft.SetOutputType(0, &out_type, 0)?;
    // D3D 管理器必须在 SetInputType 之前注入。
    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

    let in_type = mft.GetInputAvailableType(0, 0)?;
    let subtype = in_type.GetGUID(&MF_MT_SUBTYPE)?;
    println!("[14] 输入类型 subtype={:?}", subtype);
    if subtype != MFVideoFormat_NV12 {
        println!("[14] 硬件编码器首选输入不是 NV12，后续结果不可比");
    }
    let in_attrs: IMFAttributes = in_type.cast()?;
    in_attrs.SetUINT64(&MF_MT_FRAME_SIZE, ((WIDTH as u64) << 32) | HEIGHT as u64)?;
    in_attrs.SetUINT64(&MF_MT_FRAME_RATE, ((FPS as u64) << 32) | 1u64)?;
    in_attrs.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    mft.SetInputType(0, &in_type, 0)?;
    println!("[15] SetInputType(NV12) OK");

    // 注意：配完类型后不发 MFT_MESSAGE_COMMAND_FLUSH。Spike G 发了 FLUSH，
    // 导致预热期连续三次 ProcessOutput 0x8000FFFF（灾难性故障）。
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    println!("[16] 流已启动");

    let max_send = BENCH_SEND_MAX;
    let deadline = Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECONDS);
    let mut sent = 0u32;
    let mut outputs = 0u32;
    let mut first: Option<Vec<u8>> = None;
    let mut first_sps_pps = false;
    let mut stream_all: Vec<u8> = Vec::new();
    let start = Instant::now();

    while Instant::now() < deadline {
        let event = events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
        let ev_type = event.GetType()?;
        if ev_type != METransformNeedInput.0 as u32 && ev_type != METransformHaveOutput.0 as u32 {
            continue;
        }
        if ev_type == METransformHaveOutput.0 as u32 {
            let mut data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            match mft.ProcessOutput(0, &mut data, &mut status) {
                Ok(()) => {
                    let sample = (*data[0].pSample).clone();
                    if let Some(sample) = sample {
                        let contig = sample.ConvertToContiguousBuffer()?;
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut max = 0u32;
                        let mut cur = 0u32;
                        contig.Lock(&mut ptr, Some(&mut max), Some(&mut cur))?;
                        let bytes = std::slice::from_raw_parts(ptr, cur as usize);
                        outputs += 1;
                        if outputs <= 3 {
                            println!(
                                "[17] 输出 #{} {} 字节 头8字节={:02X?}",
                                outputs,
                                cur,
                                &bytes[..bytes.len().min(8)]
                            );
                        }
                        // NAL 类型 7 = SPS，8 = PPS。首段里出现说明 extradata 内联。
                        if !first_sps_pps && contains_nal(&bytes, 7) && contains_nal(&bytes, 8) {
                            first_sps_pps = true;
                            println!("[17] 首段码流内含 SPS(7)+PPS(8)");
                        }
                        if first.is_none() {
                            first = Some(bytes.to_vec());
                        }
                        stream_all.extend_from_slice(bytes);
                        contig.Unlock()?;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {}
                Err(e) => println!("[17] ProcessOutput 返回 {}", hr_text(&e)),
            }
            if outputs >= BENCH_OUTPUTS || (sent >= CORRECTNESS_FRAMES && outputs > 0) {
                // 正确性阶段先跑满 30 帧输入再看结果；吞吐阶段收满 120 段。
                if outputs >= BENCH_OUTPUTS {
                    break;
                }
            }
        }

        if ev_type == METransformNeedInput.0 as u32 {
            if sent >= max_send {
                continue;
            }
            // 每帧只做 GPU 转换 + 送编码器。
            // BGRA 填充每 30 帧才做一次：真实场景里画面由 DXGI 复制到纹理，
            // 不经过 CPU；若每帧都填 8 MB，测到的是内存带宽而不是编码链路。
            if sent % 30 == 0 {
                fill_bgra(context, bgra, sent)?;
            }
            do_blt(video_context, processor, in_view, out_view)?;
            submit_nv12(&mft, nv12, sent)?;
            sent += 1;
        }
    }

    let elapsed = start.elapsed();
    println!(
        "[18] 已送 {} 帧，收到 {} 段码流，耗时 {:?}，平均每帧 {:?}，折合 {:.1} fps",
        sent,
        outputs,
        elapsed,
        elapsed / outputs.max(1),
        outputs as f64 / elapsed.as_secs_f64()
    );
    if let Some(bytes) = first {
        let ok =
            bytes.len() >= 4 && bytes[0] == 0 && bytes[1] == 0 && bytes[2] == 0 && bytes[3] == 1;
        println!(
            "[19] 首段 Annex-B 起始码校验 = {}，SPS/PPS 内联 = {}",
            if ok { "通过" } else { "未通过" },
            first_sps_pps
        );
        println!("[19] 首 16 字节 = {:02X?}", &bytes[..bytes.len().min(16)]);
    }
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)?;
    Ok(stream_all)
}

// 在 Annex-B 码流里查找指定 NAL 类型（忽略起始码本身）。
fn contains_nal(bytes: &[u8], nal_type: u8) -> bool {
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1 {
            if bytes[i + 3] & 0x1F == nal_type {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

// 把 NV12 纹理包成 IMFSample 送进编码器；不复制像素数据。
unsafe fn submit_nv12(
    mft: &IMFTransform,
    tex: &ID3D11Texture2D,
    index: u32,
) -> windows::core::Result<()> {
    let sample = MFCreateSample()?;
    let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
    let max = buffer.GetMaxLength()?;
    buffer.SetCurrentLength(max)?;
    sample.AddBuffer(&buffer)?;
    sample.SetSampleTime((index as i64) * FRAME_DURATION_100NS)?;
    sample.SetSampleDuration(FRAME_DURATION_100NS)?;
    mft.ProcessInput(0, &sample, 0)?;
    Ok(())
}

// 用 MF H.264 解码器把编码结果解一遍，证明码流可被标准解码器消费。
// 解码器可能是同步 MFT，也可能是异步 MFT，两条路径都要支持。
unsafe fn decode_check(stream: &[u8]) -> windows::core::Result<()> {
    println!("[20] 开始解码校验，码流 {} 字节", stream.len());
    let reg = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // 解码器把 H.264 作为【输入】类型，所以放在第一个参数，不能放第二个。
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_ALL,
        Some(&reg),
        None,
        &mut activates,
        &mut count,
    )?;
    println!("[20] 可用 H.264 解码器数量 = {}", count);
    if count == 0 {
        println!("[20] 没有解码器，跳过解码校验");
        return Ok(());
    }
    let list = std::slice::from_raw_parts(activates, count as usize);
    let activate = list[0].as_ref().unwrap();
    let mft: IMFTransform = activate.ActivateObject()?;
    let attrs: IMFAttributes = mft.GetAttributes()?;
    let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0);
    println!("[20] 解码器 async={}", is_async);
    // 只有异步 MFT 才实现事件生成器；同步 MFT 直接调用会返回 E_NOINTERFACE。
    let events: Option<IMFMediaEventGenerator> = if is_async == 1 {
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        Some(mft.cast()?)
    } else {
        None
    };

    // 解码器与编码器顺序相反：必须先设【输入】类型，才能枚举输出类型。
    let in_type = MFCreateMediaType()?;
    in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
    in_type.SetUINT64(&MF_MT_FRAME_SIZE, ((WIDTH as u64) << 32) | HEIGHT as u64)?;
    in_type.SetUINT64(&MF_MT_FRAME_RATE, ((FPS as u64) << 32) | 1u64)?;
    mft.SetInputType(0, &in_type, 0)?;

    let out_type = mft.GetOutputAvailableType(0, 0)?;
    let out_sub = out_type.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
    mft.SetOutputType(0, &out_type, 0)?;
    println!("[20] 解码器就绪，输出 subtype={:?}", out_sub);

    let info = mft.GetOutputStreamInfo(0)?;
    // 未声明 PROVIDES_SAMPLES 时，调用方必须自己准备输出样本。
    let needs_sample = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0;

    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

    let units = split_access_units(stream);
    println!("[20] 切分出 {} 个访问单元", units.len());
    let mut fed = 0usize;
    let mut decoded = 0u32;

    if let Some(events) = &events {
        // ---- 异步解码器：事件驱动 ----
        let mut drain = false;
        let deadline = Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECONDS);
        while Instant::now() < deadline {
            if !drain && fed >= units.len() {
                mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
                drain = true;
            }
            let event = events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
            let ev_type = event.GetType()?;
            if ev_type == METransformNeedInput.0 as u32 {
                if fed < units.len() {
                    let sample = make_sample(units[fed], fed as u32)?;
                    match mft.ProcessInput(0, &sample, 0) {
                        Ok(()) => fed += 1,
                        Err(e) => {
                            println!("[20] 解码 ProcessInput 失败于第 {} 帧：{}", fed, hr_text(&e));
                            break;
                        }
                    }
                }
            } else if ev_type == METransformHaveOutput.0 as u32 {
                decoded += process_one_output(&mft, needs_sample, info.cbSize as usize)?;
            } else if ev_type == METransformDrainComplete.0 as u32 {
                break;
            }
        }
    } else {
        // ---- 同步解码器：直接喂帧，缓冲满时先排空 ----
        for (index, unit) in units.iter().enumerate() {
            let sample = make_sample(unit, index as u32)?;
            loop {
                match mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => {
                        fed += 1;
                        break;
                    }
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        decoded += drain_all_outputs(&mft, needs_sample, info.cbSize as usize)?;
                    }
                    Err(e) => {
                        println!("[20] 解码 ProcessInput 失败于第 {} 帧：{}", index, hr_text(&e));
                        break;
                    }
                }
            }
            decoded += drain_all_outputs(&mft, needs_sample, info.cbSize as usize)?;
        }
        // 排空解码器内部缓存的最后几帧。
        mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        decoded += drain_all_outputs(&mft, needs_sample, info.cbSize as usize)?;
    }

    println!("[20] 解码完成：送入 {} / {} 个访问单元，解出 {} 帧", fed, units.len(), decoded);
    if decoded > 0 {
        println!("[20] 判定：编码码流可被标准 H.264 解码器解码");
    } else {
        println!("[20] 判定：解码失败，码流不可用");
    }
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)?;
    Ok(())
}

// 取一次解码输出；返回 1 表示拿到一帧，0 表示当前没有更多输出。
unsafe fn process_one_output(
    mft: &IMFTransform,
    needs_sample: bool,
    cb_size: usize,
) -> windows::core::Result<u32> {
    let mut data = [MFT_OUTPUT_DATA_BUFFER {
        dwStreamID: 0,
        pSample: ManuallyDrop::new(None),
        dwStatus: 0,
        pEvents: ManuallyDrop::new(None),
    }];
    if needs_sample {
        let sample = make_output_sample(cb_size)?;
        data[0].pSample = ManuallyDrop::new(Some(sample));
    }
    let mut status = 0u32;
    match mft.ProcessOutput(0, &mut data, &mut status) {
        Ok(()) => Ok(1),
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(0),
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(0),
        Err(e) => {
            println!("[20] 解码 ProcessOutput 返回 {}", hr_text(&e));
            Ok(0)
        }
    }
}

// 反复取输出直到 NEED_MORE_INPUT，返回本次解出的帧数。
unsafe fn drain_all_outputs(
    mft: &IMFTransform,
    needs_sample: bool,
    cb_size: usize,
) -> windows::core::Result<u32> {
    let mut total = 0u32;
    loop {
        let mut data = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(None),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        if needs_sample {
            let sample = make_output_sample(cb_size)?;
            data[0].pSample = ManuallyDrop::new(Some(sample));
        }
        let mut status = 0u32;
        match mft.ProcessOutput(0, &mut data, &mut status) {
            Ok(()) => total += 1,
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(total),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => return Ok(total),
            Err(e) => {
                println!("[20] 解码 ProcessOutput 返回 {}", hr_text(&e));
                return Ok(total);
            }
        }
    }
}

// 按 AUD（NAL 类型 9）切分访问单元；没有 AUD 时退化为整段一帧。
fn split_access_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i + 4 < stream.len() {
        let sc3 = stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1;
        let sc4 = stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 0 && stream[i + 3] == 1;
        if sc4 && stream[i + 4] & 0x1F == 9 {
            starts.push(i);
            i += 5;
            continue;
        }
        if sc3 && stream[i + 3] & 0x1F == 9 {
            starts.push(i);
            i += 4;
            continue;
        }
        i += 1;
    }
    if starts.is_empty() {
        return vec![stream];
    }
    let mut out = Vec::with_capacity(starts.len());
    for (idx, start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(stream.len());
        out.push(&stream[*start..end]);
    }
    out
}

// 把一个访问单元包成带时间戳的样本。
unsafe fn make_sample(bytes: &[u8], index: u32) -> windows::core::Result<IMFSample> {
    let sample = MFCreateSample()?;
    let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    buffer.Lock(&mut ptr, None, None)?;
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    buffer.Unlock()?;
    buffer.SetCurrentLength(bytes.len() as u32)?;
    sample.AddBuffer(&buffer)?;
    sample.SetSampleTime((index as i64) * FRAME_DURATION_100NS)?;
    sample.SetSampleDuration(FRAME_DURATION_100NS)?;
    Ok(sample)
}

// 为不提供样本的解码器准备输出样本。
unsafe fn make_output_sample(size: usize) -> windows::core::Result<IMFSample> {
    let sample = MFCreateSample()?;
    let buffer = MFCreateMemoryBuffer(size.max(1) as u32)?;
    sample.AddBuffer(&buffer)?;
    Ok(sample)
}
