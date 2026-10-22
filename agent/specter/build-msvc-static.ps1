# Specter 静态运行库构建脚本（Windows 本机 / MSVC 目标）
#
# 为什么需要这个脚本：
#   Rust 只决定语言，不决定链接方式。x86_64-pc-windows-msvc 目标默认【动态】链接
#   VC++ 运行库（VCRUNTIME140.dll / msvcp140.dll / api-ms-win-crt-*.dll），
#   目标机器没装运行库时 exe 直接起不来。
#   -C target-feature=+crt-static 让 MSVC 链接器把运行库静态塞进 exe，
#   产物只依赖系统自带 DLL，可直接投放到干净 Windows。
#
# 用法（任意目录执行均可）：
#   pwsh -File agent\specter\build-msvc-static.ps1
#
# 适用范围：只对 Specter。teamserver 经 PyO3 链接 python315.dll，
#   Python 自带动态 CRT，与静态 CRT 混用会造成两个堆互相 free 的崩溃，
#   因此该开关【不】在仓库级 .cargo/config.toml 全局开启。

$ErrorActionPreference = 'Stop'

# 仓库根目录：本脚本位于 agent/specter/，需上溯两级
$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

# 目标三元组：Windows x64 + MSVC 链接器
$TargetTriple = 'x86_64-pc-windows-msvc'

# 静态运行库开关。cargo 的 --config 无法写进按目录的配置文件
# （cargo 只从【当前工作目录】向上找 .cargo/config.toml，不认包目录），
# 故用环境变量形式传入，等价比 config 的
# [target.x86_64-pc-windows-msvc] rustflags = ["-C", "target-feature=+crt-static"]
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'

Write-Host '[1/2] 以静态运行库模式编译 Specter ...'
cargo build --release -p specter --target $TargetTriple
if ($LASTEXITCODE -ne 0) {
    throw "编译失败，cargo 退出码 $LASTEXITCODE"
}

# 产物路径：workspace 统一输出到 <仓库根>/target/<三元组>/release/
$ExePath = Join-Path $RepoRoot ("target\" + $TargetTriple + "\release\specter.exe")
if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "编译声称成功但找不到产物：$ExePath"
}

Write-Host '[2/2] 产物信息：'
Get-Item -LiteralPath $ExePath | Select-Object FullName, Length, LastWriteTime | Format-List

# 体积参考：MiB = 字节 / 1048576，与 Windows 资源管理器显示一致
$SizeMiB = [math]::Round((Get-Item -LiteralPath $ExePath).Length / 1MB, 2)
Write-Host ("体积约 {0} MiB。可用 dumpbin /dependents 复核外部依赖。" -f $SizeMiB)
Write-Host '完成。'
