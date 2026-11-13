//! 构建脚本：把 payload 构建测试用的假工具链桩编译成本机可执行文件。
//!
//! payload_builder 的构建测试需要假的 `nasm` / `x86_64-w64-mingw32-gcc` 替身，
//! 用来产出可预测的输出。早期实现写成 `#!/bin/sh` 脚本，但 Windows 的
//! `CreateProcess` 根本启动不了脚本（报 os error 193），整条编译流水线在 Windows
//! 上等于没被测过。
//!
//! 现在改用 `rustc` 现场编出真正的本机可执行文件：只要有 `cargo` 就一定有 `rustc`，
//! 跨平台零额外依赖。桩的行为通过同目录的 sidecar 文件驱动，源码见
//! `build-fixtures/toolchain_stub.rs`；测试侧（`tests/support.rs`）把它复制到
//! 各个桩路径再写入 sidecar。
//!
//! 编译成功时通过 `PAYLOAD_BUILDER_STUB` 环境变量把二进制路径暴露给测试代码，
//! 测试侧用 `env!("PAYLOAD_BUILDER_STUB")` 取到。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 桩二进制在 Windows 上必须带 `.exe` 后缀，否则无法被 `CreateProcess` 启动。
/// 非 Windows 平台留空后缀，保持与 Linux/macOS 的常规可执行文件一致。
#[cfg(windows)]
const STUB_BINARY_NAME: &str = "toolchain_stub.exe";
/// 非 Windows 平台的桩文件名（无后缀）。
#[cfg(not(windows))]
const STUB_BINARY_NAME: &str = "toolchain_stub";

fn main() {
    // 桩只服务于本 crate 的测试，因此只需要在源码变动时重新编译。
    compile_toolchain_stub();
}

/// 用裸 `rustc` 把 `build-fixtures/toolchain_stub.rs` 编译成桩二进制。
///
/// 成功：`cargo::rustc-env=PAYLOAD_BUILDER_STUB=<路径>`，测试侧直接读取。
/// 失败：只打 warning，不中断构建——此时 payload 构建测试会在编译期
/// 因为 `env!("PAYLOAD_BUILDER_STUB")` 缺失而报错，能立刻定位到工具链问题。
fn compile_toolchain_stub() {
    let manifest_dir = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => dir,
        Err(_) => return,
    };
    let out_dir = match std::env::var("OUT_DIR") {
        Ok(dir) => dir,
        Err(_) => return,
    };

    let source: PathBuf = Path::new(&manifest_dir).join("build-fixtures").join("toolchain_stub.rs");
    if !source.exists() {
        println!("cargo:warning=未找到桩源码，跳过编译：{}", source.display());
        return;
    }
    println!("cargo::rerun-if-changed={}", source.display());

    let binary: PathBuf = Path::new(&out_dir).join(STUB_BINARY_NAME);
    let status = Command::new("rustc")
        .args(["--edition", "2021", "-O", "-o"])
        .arg(&binary)
        .arg(&source)
        .status();

    match status {
        Ok(exit) if exit.success() => {
            println!("cargo::rustc-env=PAYLOAD_BUILDER_STUB={}", binary.display());
        }
        Ok(exit) => {
            println!("cargo:warning=桩编译退出码 {exit}，payload 构建测试将不可用");
        }
        Err(error) => {
            println!("cargo:warning=找不到 rustc 或编译失败（{error}），payload 构建测试将不可用");
        }
    }
}
