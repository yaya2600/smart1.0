//! 诊断示例：逐个适配器 / 输出尝试建立桌面复制会话，打印 HRESULT 与取帧结果。
//!
//! 目的：当主采集路径「会话能建、永远拿不到帧」时，用它区分是整台机器的问题，
//! 还是某个显示输出 / 某个复制接口的问题。
//!
//! 运行：`cargo run -p specter --example dxgi_diag --target x86_64-pc-windows-msvc`
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_OUTDUPL_FRAME_INFO, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5,
    IDXGIOutput6, IDXGIResource,
};
use windows::core::Interface;

/// 枚举适配器上限，防御异常驱动无限返回。
const MAX_ADAPTERS: u32 = 8;
/// 每个适配器的输出枚举上限。
const MAX_OUTPUTS: u32 = 8;
/// 单次抓帧等待时长，单位毫秒。桌面静止时超时属正常。
const ACQUIRE_TIMEOUT_MS: u32 = 2000;
/// 每个输出尝试抓帧的次数。
const ACQUIRE_ATTEMPTS: usize = 3;
/// 两次抓帧之间的间隔，单位毫秒，给桌面留出刷新机会。
const ATTEMPT_GAP_MS: u64 = 200;

/// 去掉 UTF-16 字符串尾部的 0 并转成可打印文本。
fn wide(text: &[u16]) -> String {
    let len = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..len])
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: 全部是 COM 调用，参数为栈上有效指针；接口在本次循环内保持存活。
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for adapter_index in 0..MAX_ADAPTERS {
            let adapter = match factory.EnumAdapters1(adapter_index) {
                Ok(adapter) => adapter,
                Err(_) => break,
            };
            let adapter_desc = adapter.GetDesc1()?;
            println!(
                "适配器 {}: {} vendor=0x{:04X} device=0x{:04X} flags=0x{:X}",
                adapter_index,
                wide(&adapter_desc.Description),
                adapter_desc.VendorId,
                adapter_desc.DeviceId,
                adapter_desc.Flags
            );

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL_11_0;
            match D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            ) {
                Ok(()) => println!("  D3D11 设备创建成功，feature level=0x{:X}", level.0),
                Err(error) => {
                    println!("  D3D11 设备创建失败 hr=0x{:08X}", error.code().0 as u32);
                    continue;
                }
            }
            let device = match device {
                Some(device) => device,
                None => {
                    println!("  系统未返回 D3D11 设备");
                    continue;
                }
            };

            for output_index in 0..MAX_OUTPUTS {
                let output = match adapter.EnumOutputs(output_index) {
                    Ok(output) => output,
                    Err(_) => break,
                };
                let desc = output.GetDesc()?;
                println!(
                    "  输出 {}: {} attached={} rect=({},{} {}x{}) rotation={}",
                    output_index,
                    wide(&desc.DeviceName),
                    desc.AttachedToDesktop.as_bool(),
                    desc.DesktopCoordinates.left,
                    desc.DesktopCoordinates.top,
                    desc.DesktopCoordinates.right - desc.DesktopCoordinates.left,
                    desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top,
                    desc.Rotation.0
                );

                // Output6 能给出当前色域 / 色深，是 HDR、广色域问题的直接证据。
                match output.cast::<IDXGIOutput6>() {
                    Ok(output6) => match output6.GetDesc1() {
                        Ok(desc1) => println!(
                            "    Output6: colorSpace={} bitsPerColor={} minLum={:.3} maxLum={:.1}",
                            desc1.ColorSpace.0,
                            desc1.BitsPerColor,
                            desc1.MinLuminance,
                            desc1.MaxLuminance
                        ),
                        Err(error) => {
                            println!("    Output6 GetDesc1 失败 hr=0x{:08X}", error.code().0 as u32)
                        }
                    },
                    Err(_) => println!("    没有 IDXGIOutput6 接口"),
                }

                // 先试新接口：显式要 BGRA8，避开 HDR 桌面的 FP16 纹理。
                let duplication = match output.cast::<IDXGIOutput5>() {
                    Ok(output5) => {
                        match output5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                            Ok(duplication) => {
                                println!("    DuplicateOutput1(BGRA8) 成功");
                                Some(duplication)
                            }
                            Err(error) => {
                                println!(
                                    "    DuplicateOutput1(BGRA8) 失败 hr=0x{:08X}",
                                    error.code().0 as u32
                                );
                                // 诊断：HDR/高级颜色桌面只接受 FP16，单独试一次。
                                match output5.DuplicateOutput1(
                                    &device,
                                    0,
                                    &[windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT],
                                ) {
                                    Ok(duplication) => {
                                        println!("    DuplicateOutput1(FP16) 成功");
                                        Some(duplication)
                                    }
                                    Err(error) => {
                                        println!(
                                            "    DuplicateOutput1(FP16) 失败 hr=0x{:08X}",
                                            error.code().0 as u32
                                        );
                                        None
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        println!("    没有 IDXGIOutput5 接口");
                        None
                    }
                };

                let duplication = match duplication {
                    Some(duplication) => duplication,
                    None => {
                        // 新接口不可用时退回老接口，行为和产品代码保持一致。
                        let output1: IDXGIOutput1 = match output.cast() {
                            Ok(output1) => output1,
                            Err(error) => {
                                println!(
                                    "    转 IDXGIOutput1 失败 hr=0x{:08X}",
                                    error.code().0 as u32
                                );
                                continue;
                            }
                        };
                        match output1.DuplicateOutput(&device) {
                            Ok(duplication) => {
                                println!("    DuplicateOutput(老接口) 成功");
                                duplication
                            }
                            Err(error) => {
                                println!(
                                    "    DuplicateOutput(老接口) 失败 hr=0x{:08X}，跳过",
                                    error.code().0 as u32
                                );
                                continue;
                            }
                        }
                    }
                };

                let duplication_desc = duplication.GetDesc();
                println!(
                    "    复制描述: {}x{} format={} rotation={}",
                    duplication_desc.ModeDesc.Width,
                    duplication_desc.ModeDesc.Height,
                    duplication_desc.ModeDesc.Format.0,
                    duplication_desc.Rotation.0
                );

                for attempt in 0..ACQUIRE_ATTEMPTS {
                    let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                    let mut resource: Option<IDXGIResource> = None;
                    let started = Instant::now();
                    match duplication.AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut info, &mut resource)
                    {
                        Ok(()) => {
                            println!(
                                "    抓帧 {} 成功，耗时 {:?}，accumulated={} 有资源={}",
                                attempt,
                                started.elapsed(),
                                info.AccumulatedFrames,
                                resource.is_some()
                            );
                            // 拿到帧必须归还，否则后续抓帧会一直失败。
                            let _ = duplication.ReleaseFrame();
                        }
                        Err(error) => println!(
                            "    抓帧 {} 失败 hr=0x{:08X}，耗时 {:?}",
                            attempt,
                            error.code().0 as u32,
                            started.elapsed()
                        ),
                    }
                    std::thread::sleep(Duration::from_millis(ATTEMPT_GAP_MS));
                }

                // 立刻释放会话，避免占满系统并发上限（4 个）。
                drop(duplication);
            }
        }
    }
    Ok(())
}
