//! 诊断「会话失效后原地重绑」是否会泄漏内存。
//!
//! 背景：旧实现每次 `ACCESS_LOST` 都新建 D3D11 设备 + 转换器 + 编码器，
//! 实测 4~5 分钟把进程内存推到几十 GB。修复后恢复路径只在现有设备上
//! 重建 `IDXGIOutputDuplication`。本探针连续重绑 200 次并采样内存，
//! 用来证明这条路径不会累积设备级资源。

// 本探针需要调用 K32GetProcessMemoryInfo 读取当前进程的私有内存计数；
// 该调用只读、不修改进程状态，故在本文件内放开 unsafe。
#![allow(unsafe_code)]

use std::time::Instant;

use specter::screen::{CaptureOutcome, DxgiCapture};

/// 连续重绑次数。
const REBIND_COUNT: u32 = 200;

/// 每多少次打印一次内存。
const REPORT_EVERY: u32 = 20;

/// 当前进程私有内存（字节）。
fn private_bytes() -> u64 {
    // SAFETY: 只查询当前进程的内存计数器，不修改任何状态。
    unsafe {
        use windows::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        // 只有 `_EX` 变体带 `PrivateUsage` 字段（私有提交字节数），
        // 普通 PROCESS_MEMORY_COUNTERS 没有这个计数。
        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        // SAFETY: `PROCESS_MEMORY_COUNTERS_EX` 的头部字段与
        // `PROCESS_MEMORY_COUNTERS` 完全一致，`cb` 已按 `_EX` 的大小写入，
        // 因此把缓冲区指针按基类型传入是 Win32 文档允许的用法。
        let base =
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>();
        if K32GetProcessMemoryInfo(GetCurrentProcess(), base, counters.cb).as_bool() {
            counters.PrivateUsage as u64
        } else {
            0
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut capture = DxgiCapture::new()?;
    let baseline = private_bytes();
    println!("初始：{}x{} 私有内存 {} KiB", capture.width(), capture.height(), baseline / 1024);

    let started = Instant::now();
    let mut rebinds = 0u32;
    let mut failures = 0u32;
    for round in 1..=REBIND_COUNT {
        match capture.rebind() {
            Ok(_) => rebinds += 1,
            Err(error) => {
                failures += 1;
                println!("第 {round} 次重绑失败：{error}");
            }
        }
        if round % REPORT_EVERY == 0 {
            let now = private_bytes();
            println!(
                "第 {round} 次：私有内存 {} KiB（较基线 {:+} KiB），耗时 {:?}",
                now / 1024,
                (now as i64 - baseline as i64) / 1024,
                started.elapsed()
            );
        }
    }

    // 重绑后抓一次帧，确认新会话至少能建立（桌面静止时超时属正常）。
    let outcome = capture.acquire_with_timeout(500)?;
    let state = match outcome {
        CaptureOutcome::Frame(_) => "抓到帧",
        CaptureOutcome::NoChange => "无变化（会话可查询）",
        CaptureOutcome::AccessLost => "会话失效",
    };
    println!(
        "完成：成功重绑 {rebinds} 次，失败 {failures} 次，最终状态 {state}，私有内存 {} KiB",
        private_bytes() / 1024
    );
    Ok(())
}
