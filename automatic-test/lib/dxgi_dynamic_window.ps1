Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

# 长跑压测期间阻止 Windows 因无键盘鼠标输入而关闭显示器：显示器休眠后
# DXGI Desktop Duplication 不再产生新帧，会让长跑/验收在约 5 分钟后误判卡流。
Add-Type @"
using System.Runtime.InteropServices;
public static class DisplayPowerKeepAwake {
    [DllImport("kernel32.dll")]
    public static extern uint SetThreadExecutionState(uint esFlags);
}
"@
# ES_CONTINUOUS(0x80000000) | ES_SYSTEM_REQUIRED(0x1) | ES_DISPLAY_REQUIRED(0x2) = 2147483651
# PowerShell 把 0x80000003 解析为负 Int32，必须用正十进制字面量再转 UInt32。
[void][DisplayPowerKeepAwake]::SetThreadExecutionState([uint32]2147483651)

$form = New-Object System.Windows.Forms.Form
$form.Text = 'DXGI Dynamic Smoke Test'
$form.Width = 1000
$form.Height = 700
$form.StartPosition = 'CenterScreen'
$form.TopMost = $true
$form.BackColor = [System.Drawing.Color]::DarkBlue

$label = New-Object System.Windows.Forms.Label
$label.Dock = 'Fill'
$label.TextAlign = 'MiddleCenter'
$label.ForeColor = [System.Drawing.Color]::White
$label.Font = New-Object System.Drawing.Font('Segoe UI', 64, [System.Drawing.FontStyle]::Bold)
$form.Controls.Add($label)

$script:frame = 0
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 10
$timer.Add_Tick({
    $script:frame++
    $t = $script:frame
    $form.BackColor = [System.Drawing.Color]::FromArgb(($t * 37) % 256, ($t * 91) % 256, ($t * 53) % 256)
    $label.Text = "Frame $t"
    $label.ForeColor = [System.Drawing.Color]::FromArgb(255 - (($t * 37) % 256), 255 - (($t * 91) % 256), 255)
})

$form.Add_Shown({ $timer.Start() })
[System.Windows.Forms.Application]::Run($form)

