# DSH speech IME settings dialog (Windows PowerShell / WinForms).
#
# The tray helper launches this script from its "设置..." menu. It edits the IME's own
# %APPDATA%\dsh-speech-ime\config.json and never touches the shared <dataRoot>\config.json.
# Legacy fallback only: the tray's Settings... now opens the shared web settings page
# (node entry.js settings-web). Kept UTF-8 with BOM so Windows PowerShell 5.1 can parse it.
param()

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$configPath = Join-Path $env:APPDATA 'dsh-speech-ime\config.json'
$defaults = [ordered]@{
    providerId        = $null
    language          = 'auto'
    triggerMode       = 'hold'
    hotkey            = 'Ctrl+Alt+Space'
    autoCommit        = $true
    hotwordsEnabled   = $true
    hotwords          = @()
    hotwordsModels    = @('funasr')
    microphone        = $null
    maxRecordingSeconds = $null
    vadAutoStop       = $false
}

$settings = [ordered]@{}
foreach ($key in $defaults.Keys) { $settings[$key] = $defaults[$key] }
if (Test-Path -LiteralPath $configPath) {
    try {
        $existing = Get-Content -LiteralPath $configPath -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($property in $existing.PSObject.Properties) {
            $settings[$property.Name] = $property.Value
        }
    } catch {
        [System.Windows.Forms.MessageBox]::Show("读取设置失败：$($_.Exception.Message)", 'DSH 语音输入')
    }
}

$form = New-Object System.Windows.Forms.Form
$form.Text = 'DSH 语音输入设置'
$form.Width = 520
$form.Height = 470
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false
$form.MinimizeBox = $false

function Add-Label([string]$text, [int]$y) {
    $label = New-Object System.Windows.Forms.Label
    $label.Text = $text
    $label.Left = 20
    $label.Top = $y
    $label.Width = 130
    $form.Controls.Add($label)
}

Add-Label 'Provider id（留空=自动）' 20
$provider = New-Object System.Windows.Forms.TextBox
$provider.Left = 160; $provider.Top = 16; $provider.Width = 320
if ($null -ne $settings['providerId']) { $provider.Text = [string]$settings['providerId'] }
$form.Controls.Add($provider)

Add-Label '语言（auto/zh/en）' 56
$language = New-Object System.Windows.Forms.TextBox
$language.Left = 160; $language.Top = 52; $language.Width = 320
$language.Text = [string]$settings['language']
$form.Controls.Add($language)

Add-Label '热键' 92
$hotkey = New-Object System.Windows.Forms.TextBox
$hotkey.Left = 160; $hotkey.Top = 88; $hotkey.Width = 320
$hotkey.Text = [string]$settings['hotkey']
$form.Controls.Add($hotkey)

Add-Label '触发模式' 128
$mode = New-Object System.Windows.Forms.ComboBox
$mode.Left = 160; $mode.Top = 124; $mode.Width = 320
[void]$mode.Items.Add('hold')
[void]$mode.Items.Add('toggle')
$mode.SelectedItem = [string]$settings['triggerMode']
if ($mode.SelectedIndex -lt 0) { $mode.SelectedIndex = 0 }
$form.Controls.Add($mode)

Add-Label '上屏方式' 164
$autoCommit = New-Object System.Windows.Forms.CheckBox
$autoCommit.Text = '自动上屏（取消勾选则预览后确认）'
$autoCommit.Left = 160; $autoCommit.Top = 160; $autoCommit.Width = 320
$autoCommit.Checked = [bool]$settings['autoCommit']
$form.Controls.Add($autoCommit)

Add-Label '追加热词（逗号分隔）' 204
$hotwords = New-Object System.Windows.Forms.TextBox
$hotwords.Left = 160; $hotwords.Top = 200; $hotwords.Width = 320
if ($null -ne $settings['hotwords']) { $hotwords.Text = (@($settings['hotwords']) -join ', ') }
$form.Controls.Add($hotwords)

$vad = New-Object System.Windows.Forms.CheckBox
$vad.Text = '静音时自动停止录音'
$vad.Left = 160; $vad.Top = 240; $vad.Width = 320
$vad.Checked = [bool]$settings['vadAutoStop']
$form.Controls.Add($vad)

$note = New-Object System.Windows.Forms.Label
$note.Text = '保存后立即生效；helper 未运行时在下次启动时生效。'
$note.Left = 20; $note.Top = 290; $note.Width = 470
$note.ForeColor = [System.Drawing.Color]::DimGray
$form.Controls.Add($note)

$remote = New-Object System.Windows.Forms.Button
$remote.Text = '遥控器设置…'
$remote.Left = 20; $remote.Top = 350; $remote.Width = 180
$remote.Add_Click({
    $node = Join-Path (Split-Path -Parent $PSScriptRoot) 'node.exe'
    $entry = Join-Path $PSScriptRoot 'lib\ime\helper\entry.js'
    if ((Test-Path -LiteralPath $node) -and (Test-Path -LiteralPath $entry)) {
        $arguments = "`"$entry`" settings-web"
        Start-Process -FilePath $node -ArgumentList $arguments -WindowStyle Hidden
    } else {
        [System.Windows.Forms.MessageBox]::Show('找不到输入法 helper。', 'DSH 语音输入')
    }
})
$form.Controls.Add($remote)

$save = New-Object System.Windows.Forms.Button
$save.Text = '保存'
$save.Left = 300; $save.Top = 400; $save.Width = 90
$save.DialogResult = [System.Windows.Forms.DialogResult]::OK
$form.Controls.Add($save)

$cancel = New-Object System.Windows.Forms.Button
$cancel.Text = '取消'
$cancel.Left = 400; $cancel.Top = 400; $cancel.Width = 90
$cancel.DialogResult = [System.Windows.Forms.DialogResult]::Cancel
$form.Controls.Add($cancel)
$form.AcceptButton = $save
$form.CancelButton = $cancel

if ($form.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) { exit 0 }

$settings['providerId'] = if ($provider.Text.Trim().Length -eq 0) { $null } else { $provider.Text.Trim() }
$settings['language'] = $language.Text.Trim()
if ($settings['language'].Length -eq 0) { $settings['language'] = 'auto' }
$settings['hotkey'] = $hotkey.Text.Trim()
if ($settings['hotkey'].Length -eq 0) { $settings['hotkey'] = 'Ctrl+Alt+Space' }
$settings['triggerMode'] = [string]$mode.SelectedItem
$settings['autoCommit'] = $autoCommit.Checked
$settings['vadAutoStop'] = $vad.Checked
$settings['hotwords'] = @($hotwords.Text.Split(',') | ForEach-Object { $_.Trim() } | Where-Object { $_.Length -gt 0 })

$directory = Split-Path -Parent $configPath
[void][System.IO.Directory]::CreateDirectory($directory)
$json = $settings | ConvertTo-Json -Depth 5
[System.IO.File]::WriteAllText($configPath, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))

# Tell a running helper to re-read its settings (hotkey, trigger mode, ...). The
# old dialog used to write the file without this notification, so changes only
# applied after a restart. The helper may not be running; that is fine.
try {
    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', 'dsh-speech-ime-control', [System.IO.Pipes.PipeDirection]::InOut)
    $pipe.Connect(1000)
    $writer = New-Object System.IO.StreamWriter($pipe)
    $writer.AutoFlush = $true
    $writer.WriteLine('{"type":"reload"}')
    $writer.Dispose()
    $pipe.Dispose()
} catch { }
