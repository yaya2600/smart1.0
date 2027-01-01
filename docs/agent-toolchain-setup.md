# Agent Build Toolchain Setup

Each agent variant has its own build toolchain requirements. This document
covers what is needed to build each agent and how to install the prerequisites.

The quick path:

```bash
sudo ./install.sh --agents   # installs Rust cross-compile targets
sudo ./install.sh --teamserver   # installs nasm + MinGW (needed for Archon)
```

---

## Agent overview

| Agent   | Language | Target OS     | Toolchain needed |
|---------|----------|---------------|------------------|
| Demon   | C / ASM  | Windows x64   | nasm, MinGW-w64 cross-compiler (installed by `--teamserver`) |
| Archon  | C / ASM  | Windows x64   | nasm, MinGW-w64 cross-compiler (same as Demon) |
| Phantom | Rust     | Linux (glibc) | Rust + `x86_64-unknown-linux-gnu` target（非 Linux 主机另需 zig） |
| Specter | Rust     | Windows x64   | Rust + `x86_64-pc-windows-gnu` target + MinGW-w64 linker + NASM（uwd 的 GNU 汇编构建） |

---

## Demon / Archon (C / ASM — Windows)

Both Demon and Archon are built with the same toolchain.

### Requirements

- **nasm** ≥ 2.15 — assembler
- **MinGW-w64 cross-compilers** — `x86_64-w64-mingw32-gcc` and `i686-w64-mingw32-gcc`

### Install

These are installed automatically by `install.sh --teamserver`:

```bash
sudo ./install.sh --teamserver
```

The MinGW compilers are downloaded from [musl.cc](https://musl.cc/) into
`data/x86_64-w64-mingw32-cross/` and `data/i686-w64-mingw32-cross/`.

### Build Archon

```bash
cd archon
make          # builds archon.exe (x64) and archon32.exe (x86)
make clean    # remove build artefacts
```

---

## Phantom (Rust — Linux, glibc)

Phantom 动态链接 glibc（最低 2.17）。**不用 musl 静态目标**：截图（x11-dl）
和屏幕控制（XTest）依赖运行期 `dlopen` 打开 `libX11.so.6` / `libXtst.so.6`，
musl 静态 ELF 没有动态加载器，`dlopen` 必然失败。

### Requirements

- **Rust** (stable toolchain)
- Rust target: `x86_64-unknown-linux-gnu`
- **X11 头文件**：`libx11-dev` / `libxext-dev`（编译期需要）
- 非 Linux 主机：**zig**（`pip install ziglang`，或从 ziglang.org 下载并加入 PATH）

### Install

```bash
sudo ./install.sh --agents
```

Or manually:

```bash
# X11 头文件（截图 / 屏幕控制编译期依赖）
sudo apt-get install -y pkg-config libx11-dev libxext-dev

# Add Rust target
rustup target add x86_64-unknown-linux-gnu
```

非 Linux 主机上，SmartLink 会用 zig 交叉链接到 glibc 2.17（`cargo zigbuild`），
不需要 Linux 构建机。

### Build Phantom

```bash
cd phantom
cargo build --release --target x86_64-unknown-linux-gnu

# 或者在 Windows / macOS 上交叉编译（需要 zig 在 PATH 中）：
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.17
```

---

## Specter (Rust — Windows, MinGW)

Specter targets Windows and links against the MinGW runtime already installed
for the Demon/Archon toolchain.

### Requirements

- **Rust** (stable toolchain)
- Rust target: `x86_64-pc-windows-gnu`
- **MinGW-w64 linker** — `x86_64-w64-mingw32-gcc` (installed by `--teamserver`)
- **NASM** ≥ 2.15 — required since `uwd` 0.3.5 (WS-F2) assembles its GNU asm stubs via
  `nasm-rs` at build time; it must be on `PATH` when building Specter.

### Install

```bash
sudo ./install.sh --agents   # adds the Rust target
# MinGW linker is installed by --teamserver (already present if you ran that)
```

Or manually:

```bash
rustup target add x86_64-pc-windows-gnu
```

Then configure `.cargo/config.toml` to point at the musl.cc linker:

```toml
[target.x86_64-pc-windows-gnu]
linker = "data/x86_64-w64-mingw32-cross/bin/x86_64-w64-mingw32-gcc"
```

This is already configured in `specter/.cargo/config.toml`.

### Build Specter

```bash
cd specter
cargo build --release --target x86_64-pc-windows-gnu
```

---

## Windows 本机工具链（MSYS2，无需 WSL / 无需 musl.cc 下载）

在 Windows 开发机上，teamserver 的 payload_builder 通过环境变量
`SMARTLINK_MINGW_BIN`（见 `teamserver/src/payload_builder/toolchain.rs` 的
`MINGW_BIN_ENV`）或默认搜索目录 `C:\msys64\mingw64\bin`、
`C:\msys64\mingw32\bin` 定位工具链。MSYS2 装完即满足全部三项要求：

- `x86_64-w64-mingw32-gcc`（在 `mingw64\bin`）
- `i686-w64-mingw32-gcc`（在 `mingw32\bin`）
- `nasm`（在 `mingw64\bin`，单一 nasm 同时服务 x64 / x86 两个目标）

### 安装

```powershell
# 1) 装 MSYS2（winget）
winget install MSYS2.MSYS2 --accept-package-agreements --accept-source-agreements --silent

# 2) 用 MSYS2 的 pacman 装两个 mingw-w64 工具链 + nasm
C:\msys64\usr\bin\bash.exe -lc "pacman -Sy --noconfirm `
    mingw-w64-x86_64-gcc mingw-w64-i686-gcc mingw-w64-x86_64-nasm"
```

### 配置环境变量（让 teamserver 在任意终端都能找到）

把 `SMARTLINK_MINGW_BIN` 设成两个 bin 目录，用 `;` 分隔：

```powershell
# 用户级永久生效（也可写进系统变量或 session 脚本）
[System.Environment]::SetEnvironmentVariable(
    "SMARTLINK_MINGW_BIN",
    "C:\msys64\mingw64\bin;C:\msys64\mingw32\bin",
    "User")
```

不设置也行：代码默认就会搜 `C:\msys64\mingw64\bin` 与 `C:\msys64\mingw32\bin`。

### 验证

```powershell
$env:SMARTLINK_MINGW_BIN = "C:\msys64\mingw64\bin;C:\msys64\mingw32\bin"
# gcc / nasm 版本（仅工具链自检）
& "C:\msys64\mingw64\bin\x86_64-w64-mingw32-gcc.exe" --version
& "C:\msys64\mingw32\bin\i686-w64-mingw32-gcc.exe" --version
& "C:\msys64\mingw64\bin\nasm.exe" --version
# 跑 teamserver 工具链单测（真正验证解析 + 版本门槛 + 真实编译路径）
cargo test -p red-cell --lib payload_builder::
```

注意：`agent/archon/CMakeLists.txt` 是开发者便利构建脚本，其 `link_libraries`
里引用了 MSYS2 不提供的 `mscoree` / `mscorlib` 静态库，且该 CMake 工程存在
`WinMain` 多重定义问题，**不能**用 `cmake --build` 直接链出可用 exe。真实载荷
走的是 teamserver 的 gcc 直接调用路径（链接 `bcrypt` / `wininet` 等 MSYS2 自带
导入库），以 `cargo test -p red-cell --lib payload_builder::` 为准。


## Verifying your toolchains

```bash
# nasm
nasm --version          # NASM version 2.15.xx or later

# MinGW
data/x86_64-w64-mingw32-cross/bin/x86_64-w64-mingw32-gcc --version

# musl-gcc
musl-gcc --version

# Rust targets
rustup target list --installed | grep -E 'musl|windows-gnu'
```

---

## CI note

The test harness does **not** build agents — it expects pre-built binaries in
`target/` (workspace) or agent `target/` subdirectories. Run `cargo build` or
`make` in each agent directory before launching a test run that deploys agents.
