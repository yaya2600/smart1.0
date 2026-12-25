Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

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

