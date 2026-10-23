// Spike G：验证 DXGI 纹理零拷贝进入 MF 硬件 H.264 编码器。
// 目标链路：ID3D11Texture2D -> MFCreateDXGISurfaceBuffer -> IMFSample -> ProcessInput -> H.264。
// 这是临时探针，结论写入 docs/SCREEN-ENCODER-RESEARCH.md 后删除。

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::core::Interface;

// 采集分辨率固定 1080p，和本项目阶段一目标一致。
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
// 每秒 30 帧，换算成 MF 的 100 纳秒单位。
const FRAME_DURATION_100NS: i64 = 333_333;
// 正确性验证时单次最多送 30 帧。
const MAX_FRAMES: u32 = 30;
// 吞吐基准收满 120 段码流后停止计时。
const BENCH_OUTPUTS: u32 = 120;
// 吞吐基准最多送 150 帧，留出编码器内部缓存的余量。
const BENCH_SEND_MAX: u32 = 150;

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

    let mut token: u32 = 0;
    let mut manager: Option<IMFDXGIDeviceManager> = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.unwrap();
    manager.ResetDevice(&device, token)?;
    println!("[3] MFCreateDXGIDeviceManager + ResetDevice OK, token={}", token);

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
    println!("[4] 硬件 H.264 编码器数量 = {}", count);
    if count == 0 {
        return Ok(());
    }
    let list = std::slice::from_raw_parts(activates, count as usize);
    let activate = list[0].as_ref().unwrap();

    // 注意：未设置输出类型前，GetInputAvailableType 返回 0 个类型。
    // 这是 MF 的协商顺序，必须先 SetOutputType 才能枚举输入类型。
    {
        let probe: IMFTransform = activate.ActivateObject()?;
        // 异步 MFT 必须先解锁，否则 SetOutputType 返回 MF_E_TRANSFORM_ASYNC_LOCKED。
        let pattrs: IMFAttributes = probe.GetAttributes()?;
        let _ = pattrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
        let out_type = probe.GetOutputAvailableType(0, 0)?;
        probe.SetOutputType(0, &out_type, 0)?;
        let mut i = 0u32;
        loop {
            match probe.GetInputAvailableType(0, i) {
                Ok(t) => {
                    let sub = t.GetGUID(&MF_MT_SUBTYPE)?;
                    let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    println!(
                        "[5] 输入类型[{}] subtype={{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}} size={}x{}",
                        i,
                        sub.data1,
                        sub.data2,
                        sub.data3,
                        sub.data4[0],
                        sub.data4[1],
                        sub.data4[2],
                        sub.data4[3],
                        sub.data4[4],
                        sub.data4[5],
                        sub.data4[6],
                        sub.data4[7],
                        (size >> 32) as u32,
                        size as u32
                    );
                    i += 1;
                }
                Err(_) => break,
            }
        }
        println!("[5] 共 {} 个输入类型", i);
    }

    // 逐个输入类型试零拷贝。索引 0 是 NV12，索引 1 是 ARGB32。
    for index in 0u32..2 {
        let label =
            if index == 0 { "NV12 纹理 + NV12 类型" } else { "BGRA 纹理 + ARGB32 类型" };
        match try_zero_copy(activate, &device, &context, &manager, index, label, false) {
            Ok(()) => println!("[RESULT] {} 尝试结束", label),
            Err(e) => println!("[RESULT] {} 失败于: {}", label, hr_text(&e)),
        }
    }

    // 吞吐基准：纹理只上传一次，之后复用同一块显存，测编码器真实吞吐。
    match try_zero_copy(activate, &device, &context, &manager, 0, "NV12 零拷贝吞吐基准", true)
    {
        Ok(()) => println!("[RESULT] 吞吐基准结束"),
        Err(e) => println!("[RESULT] 吞吐基准失败于: {}", hr_text(&e)),
    }

    Ok(())
}

unsafe fn try_zero_copy(
    activate: &IMFActivate,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    manager: &IMFDXGIDeviceManager,
    input_index: u32,
    label: &str,
    bench: bool,
) -> windows::core::Result<()> {
    println!("\n===== 开始尝试：{} =====", label);
    let mft: IMFTransform = activate.ActivateObject()?;
    let attrs: IMFAttributes = mft.GetAttributes()?;
    let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0);
    println!("[a] async={}", is_async);
    if is_async == 1 {
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
    }
    let events: IMFMediaEventGenerator = mft.cast()?;

    let out_type = mft.GetOutputAvailableType(0, 0)?;
    mft.SetOutputType(0, &out_type, 0)?;
    println!("[b] SetOutputType OK");

    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
    println!("[c] SET_D3D_MANAGER OK");

    let in_type = mft.GetInputAvailableType(0, input_index)?;
    let sub = in_type.GetGUID(&MF_MT_SUBTYPE)?;
    let fmt: DXGI_FORMAT = if sub == MFVideoFormat_NV12 {
        DXGI_FORMAT_NV12
    } else if sub == MFVideoFormat_ARGB32 {
        DXGI_FORMAT_B8G8R8A8_UNORM
    } else {
        println!("[d] 输入类型 {} 不是 NV12/ARGB32，跳过", input_index);
        return Ok(());
    };

    let in_attrs: IMFAttributes = in_type.cast()?;
    in_attrs.SetUINT64(&MF_MT_FRAME_SIZE, ((WIDTH as u64) << 32) | (HEIGHT as u64))?;
    in_attrs.SetUINT64(&MF_MT_FRAME_RATE, ((30u64) << 32) | 1u64)?;
    in_attrs.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    mft.SetInputType(0, &in_type, 0)?;
    println!("[d] SetInputType OK, texture format = {:?}", fmt);

    mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    println!("[e] 流已启动");

    let mut tex: Option<ID3D11Texture2D> = None;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: WIDTH,
        Height: HEIGHT,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    let tex = tex.unwrap();
    println!("[f] CreateTexture2D OK");

    let max_send = if bench { BENCH_SEND_MAX } else { MAX_FRAMES };
    let deadline = Instant::now() + Duration::from_secs(if bench { 30 } else { 8 });
    let mut sent = 0u32;
    let mut outputs = 0u32;
    let mut drained = false;
    let mut first: Option<Vec<u8>> = None;
    let start = Instant::now();

    while Instant::now() < deadline {
        let result = if bench {
            events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
        } else {
            events.GetEvent(MF_EVENT_FLAG_NO_WAIT)
        };
        let event = match result {
            Ok(e) => e,
            Err(e) if !bench && e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(e) => return Err(e),
        };
        let kind = event.GetType()?;
        match kind {
            601 => {
                if sent < max_send {
                    submit_frame(&mft, &tex, fmt, &context, sent, !bench || sent == 0)?;
                    sent += 1;
                } else if !drained {
                    mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
                    drained = true;
                }
            }
            602 => {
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
                            if !bench || outputs <= 3 {
                                println!(
                                    "[g] 输出 #{} {} 字节 头8字节={:02X?}",
                                    outputs,
                                    cur,
                                    &bytes[..bytes.len().min(8)]
                                );
                            }
                            if first.is_none() {
                                first = Some(bytes.to_vec());
                            }
                            contig.Unlock()?;
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {}
                    Err(e) => println!("[g] ProcessOutput 返回 {}", hr_text(&e)),
                }
            }
            _ => {}
        }
        if bench {
            if outputs >= BENCH_OUTPUTS {
                break;
            }
        } else if outputs > 0 && sent >= MAX_FRAMES {
            break;
        }
    }

    let elapsed = start.elapsed();
    println!(
        "[h] 已送 {} 帧，收到 {} 段码流，耗时 {:?}，平均每帧 {:?}，折合 {:.1} fps",
        sent,
        outputs,
        elapsed,
        elapsed / outputs.max(1),
        outputs as f64 / elapsed.as_secs_f64()
    );
    if let Some(bytes) = first {
        let ok =
            bytes.len() >= 4 && bytes[0] == 0 && bytes[1] == 0 && bytes[2] == 0 && bytes[3] == 1;
        println!("[i] 首段码流 Annex-B 起始码校验 = {}", if ok { "通过" } else { "未通过" });
        println!("[i] 首 16 字节 = {:02X?}", &bytes[..bytes.len().min(16)]);
    }
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)?;
    Ok(())
}

unsafe fn submit_frame(
    mft: &IMFTransform,
    tex: &ID3D11Texture2D,
    fmt: DXGI_FORMAT,
    context: &ID3D11DeviceContext,
    index: u32,
    fill: bool,
) -> windows::core::Result<()> {
    if fill {
        fill_texture(context, tex, fmt, index)?;
    }
    let sample = MFCreateSample()?;
    let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
    let max = buffer.GetMaxLength()?;
    buffer.SetCurrentLength(max)?;
    sample.AddBuffer(&buffer)?;
    sample.SetSampleTime((index as i64) * FRAME_DURATION_100NS)?;
    sample.SetSampleDuration(FRAME_DURATION_100NS)?;
    mft.ProcessInput(0, &sample, 0)?;
    if index == 0 {
        println!("[f1] 首帧 ProcessInput OK（DXGI 表面缓冲 {} 字节元数据）", max);
    }
    Ok(())
}

unsafe fn fill_texture(
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    fmt: DXGI_FORMAT,
    index: u32,
) -> windows::core::Result<()> {
    let res: ID3D11Resource = tex.cast()?;
    if fmt == DXGI_FORMAT_NV12 {
        // NV12 亮度平面 + 中性色度平面，逐帧改变亮度形成可编码的运动。
        let mut data = vec![0u8; (WIDTH * HEIGHT * 3 / 2) as usize];
        let base = (index % 32) as u8 * 8;
        for y in 0..HEIGHT as usize {
            for x in 0..WIDTH as usize {
                data[y * WIDTH as usize + x] = ((x + y) as u8).wrapping_add(base);
            }
        }
        let uv = (WIDTH * HEIGHT) as usize;
        for i in uv..data.len() {
            data[i] = 128;
        }
        context.UpdateSubresource(&res, 0, None, data.as_ptr() as *const _, WIDTH, WIDTH * HEIGHT);
    } else {
        let mut data = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
        for i in 0..(WIDTH * HEIGHT) as usize {
            let v = (i + index as usize * 7) as u8;
            data[i * 4] = v;
            data[i * 4 + 1] = v.wrapping_mul(2);
            data[i * 4 + 2] = 255 - v;
            data[i * 4 + 3] = 255;
        }
        context.UpdateSubresource(
            &res,
            0,
            None,
            data.as_ptr() as *const _,
            WIDTH * 4,
            WIDTH * HEIGHT * 4,
        );
    }
    Ok(())
}
