# A small window for the live desktop test: one text box, two buttons and a label.
#
# Usage (Windows PowerShell 5.1 or PowerShell 7, single-threaded apartment):
#   powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File tools\ci\test-window.ps1 -StatusFile C:\some\folder\window.json
#
# Five times a second the window writes what really happened to it to StatusFile, as JSON: the
# text in the box, how often "Count" was pressed (and how often by the mouse), which control
# has the keyboard, and whether the window is the foreground window. The live test compares
# what OpenDive reads and does against this file, so a wrong reading and a wrong action both
# show up.
#
# Two more files beside StatusFile steer the window:
#   StatusFile + ".front"  the window brings itself to the foreground, then removes the file
#   StatusFile + ".stop"   the window closes
#
# Invariants: the window never sends keys or mouse input (OpenDive would take that for a person
# at the keyboard and pause); it closes by itself after MaxSeconds; a failure inside a handler
# is written to StatusFile + ".error" and never opens a dialog. Plain ASCII only (see lib.ps1).
param(
    [Parameter(Mandatory = $true)][string]$StatusFile,
    [string]$Title = 'OpenDive CI window',
    [int]$MaxSeconds = 600
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -Namespace OpenDiveCi -Name Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
[DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr window);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, IntPtr processId);
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint thread, uint attachTo, bool attach);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int count);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr window, System.Text.StringBuilder text, int count);
'@

$utf8 = New-Object System.Text.UTF8Encoding($false)
$frontFile = $StatusFile + '.front'
$stopFile = $StatusFile + '.stop'
$errorFile = $StatusFile + '.error'
$tickMs = 200
# Counters the handlers change. A hashtable, so every handler sees the same one.
$state = @{ clicks = 0; mouseClicks = 0; clears = 0; ticks = 0 }

function Write-Failure {
    param($Problem)
    try { [System.IO.File]::AppendAllText($errorFile, ("{0}`n" -f $Problem), $utf8) } catch { }
}

function Get-WindowTitle {
    param([IntPtr]$Window)
    if ($Window -eq [IntPtr]::Zero) { return '' }
    $buffer = New-Object System.Text.StringBuilder 256
    [void][OpenDiveCi.Native]::GetWindowText($Window, $buffer, $buffer.Capacity)
    return $buffer.ToString()
}

function Get-WindowClass {
    param([IntPtr]$Window)
    if ($Window -eq [IntPtr]::Zero) { return '' }
    $buffer = New-Object System.Text.StringBuilder 256
    [void][OpenDiveCi.Native]::GetClassName($Window, $buffer, $buffer.Capacity)
    return $buffer.ToString()
}

# Ask Windows to make this the foreground window. Windows may refuse a program that did not
# receive the last input; joining the input queue of the window that is in front lifts that.
function Request-Foreground {
    $mine = $form.Handle
    if ([OpenDiveCi.Native]::GetForegroundWindow() -eq $mine) { return }
    $form.Activate()
    [void][OpenDiveCi.Native]::SetForegroundWindow($mine)
    $front = [OpenDiveCi.Native]::GetForegroundWindow()
    if ($front -eq $mine -or $front -eq [IntPtr]::Zero) { return }
    $frontThread = [OpenDiveCi.Native]::GetWindowThreadProcessId($front, [IntPtr]::Zero)
    $myThread = [OpenDiveCi.Native]::GetCurrentThreadId()
    if ($frontThread -eq 0 -or $frontThread -eq $myThread) { return }
    if ([OpenDiveCi.Native]::AttachThreadInput($myThread, $frontThread, $true)) {
        [void][OpenDiveCi.Native]::BringWindowToTop($mine)
        [void][OpenDiveCi.Native]::SetForegroundWindow($mine)
        [void][OpenDiveCi.Native]::AttachThreadInput($myThread, $frontThread, $false)
    }
}

function Write-Status {
    $front = [OpenDiveCi.Native]::GetForegroundWindow()
    $focus = ''
    if ($box.Focused) { $focus = 'input' } elseif ($countButton.Focused) { $focus = 'count' } elseif ($clearButton.Focused) { $focus = 'clear' }
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $status = [ordered]@{
        ready           = $true
        pid             = $PID
        session         = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
        interactive     = [Environment]::UserInteractive
        screen          = ('{0}x{1}' -f $screen.Width, $screen.Height)
        title           = $form.Text
        foreground      = ($front -eq $form.Handle)
        foregroundTitle = (Get-WindowTitle $front)
        foregroundClass = (Get-WindowClass $front)
        text            = $box.Text
        clicks          = $state.clicks
        mouseClicks     = $state.mouseClicks
        clears          = $state.clears
        label           = $label.Text
        focus           = $focus
        ticks           = $state.ticks
    }
    # A reader may hold the file for a moment; the next tick writes again.
    try { [System.IO.File]::WriteAllText($StatusFile, ($status | ConvertTo-Json -Compress), $utf8) } catch { }
}

# A failure inside a handler goes to the error file instead of a dialog that would wait for a click.
try {
    [System.Windows.Forms.Application]::SetUnhandledExceptionMode([System.Windows.Forms.UnhandledExceptionMode]::CatchException)
    [System.Windows.Forms.Application]::add_ThreadException({ param($source, $problem) Write-Failure $problem.Exception })
} catch { Write-Failure $_ }
[System.Windows.Forms.Application]::EnableVisualStyles()

$form = New-Object System.Windows.Forms.Form
$form.Text = $Title
$form.Font = New-Object System.Drawing.Font('Segoe UI', 11)
$form.StartPosition = [System.Windows.Forms.FormStartPosition]::Manual
# Below the top centre of the screen, where OpenDive draws its own status pill.
$form.Location = New-Object System.Drawing.Point(80, 160)
$form.ClientSize = New-Object System.Drawing.Size(520, 230)
$form.FormBorderStyle = [System.Windows.Forms.FormBorderStyle]::FixedSingle
$form.MaximizeBox = $false
$form.MinimizeBox = $false
$form.TopMost = $true

$caption = New-Object System.Windows.Forms.Label
$caption.Text = 'Smoke input'
$caption.Location = New-Object System.Drawing.Point(20, 16)
$caption.AutoSize = $true

$box = New-Object System.Windows.Forms.TextBox
$box.Name = 'SmokeInput'
$box.AccessibleName = 'Smoke input'
$box.Location = New-Object System.Drawing.Point(20, 46)
$box.Size = New-Object System.Drawing.Size(480, 30)
$box.TabIndex = 0

$countButton = New-Object System.Windows.Forms.Button
$countButton.Name = 'Count'
$countButton.Text = 'Count'
$countButton.Location = New-Object System.Drawing.Point(20, 100)
$countButton.Size = New-Object System.Drawing.Size(150, 46)
$countButton.TabIndex = 1

$clearButton = New-Object System.Windows.Forms.Button
$clearButton.Name = 'ClearBox'
$clearButton.Text = 'Clear box'
$clearButton.Location = New-Object System.Drawing.Point(190, 100)
$clearButton.Size = New-Object System.Drawing.Size(150, 46)
$clearButton.TabIndex = 2

$label = New-Object System.Windows.Forms.Label
$label.Name = 'Clicks'
$label.Text = 'Clicks: 0'
$label.Location = New-Object System.Drawing.Point(20, 170)
$label.AutoSize = $true

# The caption goes in just before the box, so a reader that names a text box after the label
# in front of it finds the same name as one that reads the box's own accessible name.
$form.Controls.Add($caption)
$form.Controls.Add($box)
$form.Controls.Add($countButton)
$form.Controls.Add($clearButton)
$form.Controls.Add($label)
$form.ActiveControl = $box

$countButton.Add_Click({
    try {
        $state.clicks = $state.clicks + 1
        $label.Text = 'Clicks: {0}' -f $state.clicks
    } catch { Write-Failure $_ }
})
# Raised only for a real mouse click, not for a press through the accessibility interface.
$countButton.Add_MouseClick({ $state.mouseClicks = $state.mouseClicks + 1 })
$clearButton.Add_Click({
    try {
        $state.clears = $state.clears + 1
        $box.Text = ''
    } catch { Write-Failure $_ }
})

$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = $tickMs
$timer.Add_Tick({
    try {
        $state.ticks = $state.ticks + 1
        if ((Test-Path -LiteralPath $stopFile) -or ($state.ticks * $tickMs -ge $MaxSeconds * 1000)) {
            $form.Close()
            return
        }
        $asked = Test-Path -LiteralPath $frontFile
        # For its first five seconds, and whenever asked, the window tries to get in front.
        if ($asked -or $state.ticks -le 25) { Request-Foreground }
        if ($asked -and ([OpenDiveCi.Native]::GetForegroundWindow() -eq $form.Handle)) {
            Remove-Item -LiteralPath $frontFile -Force -ErrorAction SilentlyContinue
        }
        Write-Status
    } catch { Write-Failure $_ }
})

$form.Add_Shown({
    try {
        Request-Foreground
        Write-Status
        $timer.Start()
    } catch { Write-Failure $_ }
})
$form.Add_FormClosed({ $timer.Stop() })

[System.Windows.Forms.Application]::Run($form)
