//! 手工验证 S5：GPU 内 BGRA → NV12。
//!
//! 运行：`cargo run -p specter --example nv12_probe --target x86_64-pc-windows-msvc`
//!
//! 做法：真实抓屏 5 秒，每帧调用一次 `Nv12Converter::convert`；
//! 结束后等 GPU 跑完，把最后一张 NV12 纹理回读到内存统计亮度/色度，
//! 证明 Blt 真的产出了画面（而不是全黑或全零）。
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

use specter::screen::{CaptureOutcome, DxgiCapture, Nv12Converter};

/// 采样时长，单位秒。
const SAMPLE_SECONDS: u64 = 5;

/// 回读时统计 Y 平面的采样步长（每 4 个像素取 1 个），降低统计耗时。
const LUMA_STEP: usize = 4;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut capture = DxgiCapture::new()?;
    let mut converter = Nv12Converter::new(
        capture.device(),
        capture.context(),
        capture.width(),
        capture.height(),
        capture.rotation(),
    )?;
    println!(
        "转换器就绪: 输入 {}x{} -> 输出 {}x{}，旋转 {:?}，槽位 {}，色彩空间 {}",
        converter.input_width(),
        converter.input_height(),
        converter.width(),
        converter.height(),
        converter.rotation(),
        converter.slot_count(),
        if converter.uses_modern_color_space() {
            "DXGI（BT.709 limited）"
        } else {
            "旧版位域（BT.709 limited）"
        }
    );

    let start = Instant::now();
    let mut frames: u64 = 0;
    let mut submit_nanos: u128 = 0;
    let mut last_frame = false;
    let mut last_slot: Option<usize> = None;

    while start.elapsed() < Duration::from_secs(SAMPLE_SECONDS) {
        match capture.acquire()? {
            CaptureOutcome::Frame(frame) => {
                let convert_start = Instant::now();
                let slot = converter.convert(frame.texture())?;
                submit_nanos += convert_start.elapsed().as_nanos();
                frames += 1;
                last_slot = Some(slot);
                last_frame = true;
                capture.release()?;
            }
            CaptureOutcome::NoChange => {}
            CaptureOutcome::AccessLost => {
                capture = DxgiCapture::new()?;
                converter = Nv12Converter::new(
                    capture.device(),
                    capture.context(),
                    capture.width(),
                    capture.height(),
                    capture.rotation(),
                )?;
                last_slot = None;
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!("采样 {:.2}s，转换 {} 帧", elapsed, frames);
    if frames == 0 {
        println!("判定：这段时间桌面没有变化，没有可验证的帧");
        return Ok(());
    }
    println!(
        "Blt 提交耗时：平均 {:.3} ms/帧（只是 CPU 提交命令的时间，GPU 异步执行）",
        submit_nanos as f64 / frames as f64 / 1_000_000.0
    );

    // 等 GPU 把队列里的转换全部跑完，否则回读可能读到旧内容。
    wait_for_gpu(capture.device(), capture.context())?;
    let slot = last_slot.ok_or("没有成功转换的帧")?;
    let texture = converter.texture(slot).ok_or("转换器没有返回对应槽位的纹理")?;
    let stats = readback_luma(capture.device(), capture.context(), texture)?;
    println!(
        "回读 NV12：Y min={} max={} mean={:.1}，U mean={:.1}，V mean={:.1}",
        stats.0, stats.1, stats.2, stats.3, stats.4
    );
    if last_frame && stats.1 > stats.0 && stats.2 > 1.0 {
        println!("判定：GPU 内 BGRA→NV12 转换成功，输出纹理有真实画面");
    } else {
        println!("判定：输出纹理可疑（全黑或全零），转换链路需要排查");
    }
    Ok(())
}

/// 提交一个事件查询并等待 GPU 执行到该点。
fn wait_for_gpu(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
) -> Result<(), Box<dyn std::error::Error>> {
    let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
    let mut query: Option<ID3D11Query> = None;
    // SAFETY: device / context 有效，desc 指向栈上数据。
    unsafe {
        device.CreateQuery(&desc, Some(&mut query))?;
    }
    let query = query.ok_or("系统未返回 ID3D11Query")?;
    // SAFETY: query 与 context 有效。
    unsafe {
        context.End(&query);
        while context.GetData(&query, None, 0, 0).is_err() {
            std::hint::spin_loop();
        }
    }
    Ok(())
}

/// 把 NV12 纹理拷到暂存纹理并统计亮度/色度，返回 (Ymin, Ymax, Ymean, Umean, Vmean)。
fn readback_luma(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    source: &ID3D11Texture2D,
) -> Result<(u8, u8, f64, f64, f64), Box<dyn std::error::Error>> {
    let mut source_desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: source 有效。
    unsafe { source.GetDesc(&mut source_desc) };

    // 暂存纹理：CPU 可读，格式与尺寸必须和源纹理一致才能 CopyResource。
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: source_desc.Width,
        Height: source_desc.Height,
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
    // SAFETY: device 有效，描述指向栈上数据。
    unsafe {
        device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
    }
    let staging = staging.ok_or("系统未返回暂存 ID3D11Texture2D")?;

    // SAFETY: 两张纹理格式尺寸一致，context 有效。
    unsafe {
        context.CopyResource(&staging, source);
    }
    wait_for_gpu(device, context)?;

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: staging 已创建为 CPU 可读，映射成功后指针在 Unmap 前有效。
    unsafe {
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    }

    let width = source_desc.Width as usize;
    let height = source_desc.Height as usize;
    let pitch = mapped.RowPitch as usize;
    let base = mapped.pData as *const u8;

    let mut y_min = u8::MAX;
    let mut y_max = 0u8;
    let mut y_sum: u64 = 0;
    let mut y_count: u64 = 0;
    let mut u_sum: u64 = 0;
    let mut v_sum: u64 = 0;
    let mut uv_count: u64 = 0;

    // SAFETY: 逐行读取 Y 平面；行数、步长都限制在纹理尺寸内。
    unsafe {
        for row in 0..height {
            let line = base.add(row * pitch);
            let mut column = 0usize;
            while column < width {
                let value = *line.add(column);
                y_min = y_min.min(value);
                y_max = y_max.max(value);
                y_sum += u64::from(value);
                y_count += 1;
                column += LUMA_STEP;
            }
        }
        // NV12 的 UV 平面紧接在 Y 平面之后，两两交错存放 U、V。
        let chroma_rows = height / 2;
        for row in 0..chroma_rows {
            let line = base.add((height + row) * pitch);
            let mut column = 0usize;
            while column + 1 < width {
                u_sum += u64::from(*line.add(column));
                v_sum += u64::from(*line.add(column + 1));
                uv_count += 1;
                column += LUMA_STEP * 2;
            }
        }
    }

    // SAFETY: 读取结束，解除映射。
    unsafe {
        context.Unmap(&staging, 0);
    }

    Ok((
        y_min,
        y_max,
        y_sum as f64 / y_count.max(1) as f64,
        u_sum as f64 / uv_count.max(1) as f64,
        v_sum as f64 / uv_count.max(1) as f64,
    ))
}
