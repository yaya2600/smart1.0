#requires -Version 5.1
[CmdletBinding()]
param(
    [switch]$Build
)

# Gate: app/assets/plugins/*.dll are the exact files embedded by master's
# `include_bytes!`. They must match the current release build outputs of the
# seven plugin crates; otherwise a stale DLL could be shipped with fresh code.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$route = Join-Path $repo 'target\x86_64-pc-windows-gnu\release'

$plugins = @(
    @{ Slot = 'kerberos'; Package = 'specter-kerberos-plugin'; Dll = 'specter_kerberos_plugin.dll' },
    @{ Slot = 'token'; Package = 'specter-token-plugin'; Dll = 'specter_token_plugin.dll' },
    @{ Slot = 'net'; Package = 'specter-net-plugin'; Dll = 'specter_net_plugin.dll' },
    @{ Slot = 'clip-rt'; Package = 'specter-clipboard-plugin'; Dll = 'specter_clipboard_plugin.dll' },
    @{ Slot = 'input-rt'; Package = 'specter-input-plugin'; Dll = 'specter_input_plugin.dll' },
    @{ Slot = 'persist'; Package = 'specter-persist-plugin'; Dll = 'specter_persist_plugin.dll' }
    @{ Slot = 'screen-capture'; Package = 'specter-screen-capture-plugin'; Dll = 'specter_screen_capture_plugin.dll' }
)

if ($Build) {
    $oldRustFlags = $env:RUSTFLAGS
    $env:RUSTFLAGS = if ($oldRustFlags) {
        "$oldRustFlags -C target-feature=+crt-static"
    } else {
        '-C target-feature=+crt-static'
    }
    try {
        foreach ($plugin in $plugins) {
            Write-Host ("building {0} ({1})" -f $plugin.Package, $plugin.Slot)
            & cargo build -p $plugin.Package --release --target x86_64-pc-windows-gnu | Out-Host
            if ($LASTEXITCODE -ne 0) {
                Write-Host ("RESULT: FAIL (build {0} exited {1})" -f $plugin.Package, $LASTEXITCODE)
                exit 1
            }
        }
    } finally {
        $env:RUSTFLAGS = $oldRustFlags
    }
}

$fail = 0
foreach ($plugin in $plugins) {
    $asset = Join-Path $repo ("app\assets\plugins\{0}.dll" -f $plugin.Slot)
    $built = Join-Path $route $plugin.Dll
    if (-not (Test-Path -LiteralPath $asset)) {
        Write-Host ("FAIL {0}: missing asset {1}" -f $plugin.Slot, $asset)
        $fail += 1
        continue
    }
    if (-not (Test-Path -LiteralPath $built)) {
        Write-Host ("FAIL {0}: missing build output {1}; run this script with -Build" -f $plugin.Slot, $built)
        $fail += 1
        continue
    }
    $assetHash = (Get-FileHash -LiteralPath $asset -Algorithm SHA256).Hash
    $builtHash = (Get-FileHash -LiteralPath $built -Algorithm SHA256).Hash
    if ($assetHash -ne $builtHash) {
        Write-Host ("FAIL {0}: stale embedded DLL (asset={1} built={2})" -f $plugin.Slot, $assetHash.Substring(0, 12), $builtHash.Substring(0, 12))
        $fail += 1
    } else {
        Write-Host ("PASS {0}: {1}" -f $plugin.Slot, $assetHash.Substring(0, 12))
    }
}

if ($fail -gt 0) {
    Write-Host ("RESULT: FAIL ({0} plugin assets stale/missing)" -f $fail)
    exit 1
}
Write-Host ("RESULT: PASS ({0} plugin assets match release build outputs)" -f $plugins.Count)
