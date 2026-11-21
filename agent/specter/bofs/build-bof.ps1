# 编译 bofs/*/*.c 成同名 .o（COFF 目标文件），供 Specter 的 inline-execute 使用。
#
# 用法（仓库根目录）：
#   pwsh -File agent\specter\bofs\build-bof.ps1
#
# 参数：
#   -Toolchain  交叉编译器可执行文件名，默认 x86_64-w64-mingw32-gcc
#               （Windows 上装了 mingw-w64 也可能叫 gcc，此时显式传 -Toolchain gcc）
#
# 退出码：0 = 全部成功；1 = 工具链缺失或任一文件编译失败。

param(
    [string]$Toolchain = "x86_64-w64-mingw32-gcc"
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path

$compiler = Get-Command $Toolchain -ErrorAction SilentlyContinue
if (-not $compiler) {
    Write-Error ("找不到编译器 '{0}'。请安装 mingw-w64 并把它加入 PATH，" -f $Toolchain)
    exit 1
}

$sources = Get-ChildItem -Path $scriptDir -Recurse -Filter *.c -File
if (-not $sources -or $sources.Count -eq 0) {
    Write-Host "bofs/ 下没有 .c 源文件，无需编译。"
    exit 0
}

$failed = 0
foreach ($src in $sources) {
    $out = [System.IO.Path]::ChangeExtension($src.FullName, ".o")
    Write-Host ("编译 {0}" -f $src.FullName)
    # -c      只编译不链接，产出可重定位 COFF 目标文件
    # -O2     常规优化，BOF 体积小、执行快
    # -fno-stack-protector / -fno-asynchronous-unwind-tables 去掉 MSVC 加载器
    #         不需要的辅助节，减小体积并避免引入额外重定位。
    & $compiler.Source -c -O2 -fno-stack-protector -fno-asynchronous-unwind-tables -o $out $src.FullName
    if ($LASTEXITCODE -ne 0) {
        Write-Host ("编译失败（原始错误见上）：{0}" -f $src.FullName) -ForegroundColor Red
        $failed++
        continue
    }
    $size = (Get-Item $out).Length
    Write-Host ("  完成 {0}（{1} 字节）" -f $out, $size)
}

if ($failed -gt 0) {
    Write-Host ("{0} 个文件编译失败。" -f $failed) -ForegroundColor Red
    exit 1
}
Write-Host ("全部完成，共 {0} 个 BOF。" -f $sources.Count)
exit 0