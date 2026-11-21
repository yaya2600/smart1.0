# 编译 bofs/*/*.c 成同名 .o（COFF 目标文件），供 Specter 的 inline-execute 使用。
#
# 用法（仓库根目录）：
#   pwsh -File agent\specter\bofs\build-bof.ps1
#   pwsh -File agent\specter\bofs\build-bof.ps1 -Msvc     # 强制走 MSVC
#
# 工具链选择顺序：
#   1) mingw-w64 的 x86_64-w64-mingw32-gcc（在 PATH 里就用它）
#   2) 本机已安装的 Visual Studio（用 vswhere 定位 vcvars64.bat + cl.exe）
#   3) 都没有才报错退出
#
# 为什么要有 MSVC 回退：用户在 Windows 上常常没有 mingw-w64，但装了 Visual
# Studio。cl /c 产出的同样是 x86-64 COFF 目标文件，正是 BOF 加载器要的格式；
# 换编译器不影响产物格式，只是命令行参数不同。
#
# 退出码：0 = 全部成功；1 = 工具链缺失或任一文件编译失败。

param(
    [string]$Toolchain = "x86_64-w64-mingw32-gcc",
    [switch]$Msvc
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path

# ---------------------------------------------------------------------------
# 工具链探测
# ---------------------------------------------------------------------------

# 描述当前选中的工具链，供日志和失败提示用。
$toolchainKind = $null
$mingwPath = $null
$msvcVcVars = $null
$msvcCl = $null

if (-not $Msvc) {
    $mingw = Get-Command $Toolchain -ErrorAction SilentlyContinue
    if ($mingw) {
        $toolchainKind = "mingw"
        $mingwPath = $mingw.Source
    }
}

if (-not $toolchainKind) {
    # vswhere 是 VS 2017 起自带的定位器，路径固定，不依赖 PATH。
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path -LiteralPath $vswhere)) {
        Write-Host "找不到 vswhere.exe：" -NoNewline
        Write-Host $vswhere -ForegroundColor Yellow
    } else {
        # 只要装了 C++ x64 工具集的实例，避免选到只有 Web/移动负载的 VS。
        $installRoot = & $vswhere -products * -latest `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -property installationPath 2>$null
        if ($installRoot) {
            $vcvars = Join-Path $installRoot.Trim() "VC\Auxiliary\Build\vcvars64.bat"
            if (Test-Path -LiteralPath $vcvars) {
                # cl.exe 在 VC\Tools\MSVC\<版本>\bin\Hostx64\x64\ 下。
                # 按版本号挑最新的，避免字符串排序把 14.9 排到 14.51 前面。
                $msvcRoot = Join-Path $installRoot.Trim() "VC\Tools\MSVC"
                $bestVersion = $null
                $bestCl = $null
                foreach ($dir in (Get-ChildItem -LiteralPath $msvcRoot -Directory -ErrorAction SilentlyContinue)) {
                    $clCandidate = Join-Path $dir.FullName "bin\Hostx64\x64\cl.exe"
                    if (-not (Test-Path -LiteralPath $clCandidate)) { continue }

                    $parsed = $null
                    $parsedOk = [version]::TryParse($dir.Name, [ref]$parsed)
                    if (-not $bestCl) {
                        # 第一个可用实例先占位，后面再按版本号覆盖。
                        $bestCl = $clCandidate
                        if ($parsedOk) { $bestVersion = $parsed }
                        continue
                    }
                    if ($parsedOk -and (-not $bestVersion -or $parsed -gt $bestVersion)) {
                        $bestCl = $clCandidate
                        $bestVersion = $parsed
                    }
                }
                if ($bestCl) {
                    $toolchainKind = "msvc"
                    $msvcVcVars = $vcvars
                    $msvcCl = $bestCl
                }
            }
        }
    }
}

if (-not $toolchainKind) {
    Write-Host "找不到可用的 COFF 编译器。" -ForegroundColor Red
    Write-Host ("  已尝试：{0}（PATH）" -f $Toolchain)
    Write-Host "  已尝试：Visual Studio vcvars64.bat（vswhere 定位）"
    Write-Host "解决办法（二选一）："
    Write-Host "  1) 安装 Visual Studio 的「使用 C++ 的桌面开发」负载；"
    Write-Host "  2) 安装 mingw-w64 并把 x86_64-w64-mingw32-gcc 加入 PATH。"
    exit 1
}

if ($toolchainKind -eq "mingw") {
    Write-Host ("工具链：mingw-w64（{0}）" -f $mingwPath)
} else {
    Write-Host ("工具链：MSVC（{0}）" -f $msvcCl)
}

# ---------------------------------------------------------------------------
# 编译
# ---------------------------------------------------------------------------

$sources = Get-ChildItem -Path $scriptDir -Recurse -Filter *.c -File
if (-not $sources -or $sources.Count -eq 0) {
    Write-Host "bofs/ 下没有 .c 源文件，无需编译。"
    exit 0
}

# 把子进程输出原样打到控制台（不经管道返回，避免被调用方当成返回值收集），
# 再把退出码作为函数唯一返回值。
function Show-ProcessOutput {
    param([object[]]$Lines)
    foreach ($line in $Lines) {
        if ($null -ne $line) { Write-Host ([string]$line) }
    }
}

# 用 mingw 编译一个文件，返回退出码。
function Invoke-MingwCompile {
    param([string]$Compiler, [string]$Source, [string]$Out)

    # -c      只编译不链接，产出可重定位 COFF 目标文件
    # -O2     常规优化，BOF 体积小、执行快
    # -fno-stack-protector / -fno-asynchronous-unwind-tables 去掉加载器
    #         不需要的辅助节，减小体积并避免引入额外重定位。
    $lines = & $Compiler -c -O2 -fno-stack-protector -fno-asynchronous-unwind-tables -o $Out $Source 2>&1
    $exit = $LASTEXITCODE
    Show-ProcessOutput $lines
    return [int]$exit
}

# 用 MSVC 编译一个文件，返回退出码。
function Invoke-MsvcCompile {
    param([string]$Cl, [string]$VcVars, [string]$Source, [string]$Out)

    # /nologo         不打印版权横幅
    # /c              只编译不链接
    # /utf-8          源文件按 UTF-8 读、字符串按 UTF-8 执行字符集写。
    #                 不加会按系统代码页（中文 Windows 是 936/GBK）读，
    #                 源码里的中文字符串会把结尾引号吞掉，报 C2001。
    # /O2             优化
    # /GS-            去掉栈保护 cookie。BOF 没有 CRT 初始化，
    #                 留着会引 __security_cookie 外部符号，加载器解析不到。
    # /Zl             不在 .drectve 里写默认库名，减小无用元数据
    # /favor:AMD64    按 x64 微架构优化
    # /Fo:            显式指定输出名，保持 .o 后缀（cl 默认是 .obj）
    $clArgs = "/nologo /c /utf-8 /O2 /GS- /Zl /favor:AMD64 /Fo:`"$Out`" `"$Source`""

    # vcvars64.bat 只能在 cmd 里 call，且环境变量只对该 cmd 子进程有效。
    # 拼成临时 .cmd 再跑，避免多层引号在 PowerShell -> cmd 之间被改写。
    $bat = [System.IO.Path]::GetTempFileName() + ".cmd"
    $batBody = "@echo off`r`ncall `"$VcVars`" >nul`r`n`"$Cl`" $clArgs`r`n"
    # .cmd 由 cmd.exe 按系统 OEM 代码页（中文 Windows 是 936）读取，
    # 用 OEM 编码写，路径里带中文才不会乱码。
    $oem = [System.Text.Encoding]::GetEncoding([System.Globalization.CultureInfo]::CurrentCulture.TextInfo.OEMCodePage)
    [System.IO.File]::WriteAllText($bat, $batBody, $oem)
    try {
        $lines = & cmd.exe /c $bat 2>&1
        $exit = $LASTEXITCODE
    } finally {
        [System.IO.File]::Delete($bat)
    }
    Show-ProcessOutput $lines
    return [int]$exit
}
$failed = 0
foreach ($src in $sources) {
    $out = [System.IO.Path]::ChangeExtension($src.FullName, ".o")
    Write-Host ("编译 {0}" -f $src.FullName)

    if ($toolchainKind -eq "mingw") {
        $code = Invoke-MingwCompile -Compiler $mingwPath -Source $src.FullName -Out $out
    } else {
        $code = Invoke-MsvcCompile -Cl $msvcCl -VcVars $msvcVcVars -Source $src.FullName -Out $out
    }

    if ($code -ne 0) {
        Write-Host ("编译失败（原始错误见上）：{0}" -f $src.FullName) -ForegroundColor Red
        $failed++
        continue
    }
    if (-not (Test-Path -LiteralPath $out)) {
        Write-Host ("编译返回 0 但没有产物：{0}" -f $out) -ForegroundColor Red
        $failed++
        continue
    }
    $size = (Get-Item -LiteralPath $out).Length
    Write-Host ("  完成 {0}（{1} 字节）" -f $out, $size)
}

if ($failed -gt 0) {
    Write-Host ("{0} 个文件编译失败。" -f $failed) -ForegroundColor Red
    exit 1
}
Write-Host ("全部完成，共 {0} 个 BOF。" -f $sources.Count)
exit 0
