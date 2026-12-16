# The live desktop test for Windows: OpenDive reads and drives a real window.
#
# Usage (PowerShell 7 or Windows PowerShell 5.1, in a signed-in desktop session):
#   pwsh tools\ci\live-windows.ps1 [-Exe target\debug\opendive.exe] [-OutDir some\folder]
#
# It moves the real mouse and types on the real keyboard for about a minute. On your own
# computer, keep your hands off the mouse and the keyboard while it runs.
#
# What it does:
#   1. Opens tools\ci\test-window.ps1 (a text box, two buttons and a label) and waits until it
#      is the foreground window.
#   2. `opendive state` must list the window, its text box, its buttons and its label.
#   3. `opendive doctor --no-model` must find nothing to fix and must name the window.
#   4. `opendive run`, five times, with a scripted model: a fixed reply given in the settings
#      file ([provider] service = "mock", replies in [provider.extra_body]), so no network and
#      no key. The runs type a line, press a button with the mouse, press a second button and
#      type into the box they had left, press at --speed fastest, and press with the overlay
#      on. After each run the window's own record and a fresh `opendive state` must both show
#      the change.
# Every output is printed, and also saved in OutDir (state-*.txt, state-*.json, run-*.txt,
# doctor.txt, window.json).
#
# Invariants: OPENDIVE_HOME is a fresh folder, so no real settings or saved keys are read, and
# the self-update is off; every wait has a limit and says what it waited for; all checks run
# even after one fails; the window is closed at the end whatever happened; the exit code is 1
# when any check failed and 2 when the test could not start. Plain ASCII only (see lib.ps1).
param(
    [string]$Exe = '',
    [string]$OutDir = ''
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib.ps1')

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\debug\opendive.exe' }
if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Host ('The opendive program was not found at {0}. Build it first: cargo build -p opendive-cli --locked' -f $Exe)
    exit 2
}
$Exe = (Resolve-Path -LiteralPath $Exe).Path

$work = Join-Path ([System.IO.Path]::GetTempPath()) ('opendive-live-' + [Guid]::NewGuid().ToString('N'))
$settingsDir = Join-Path $work 'home'
[void](New-Item -ItemType Directory -Force -Path $settingsDir)
if ($OutDir -eq '') { $OutDir = Join-Path $work 'out' }
[void](New-Item -ItemType Directory -Force -Path $OutDir)
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path

$utf8 = New-Object System.Text.UTF8Encoding($false)
$windowTitle = 'OpenDive CI window'
$statusFile = Join-Path $work 'window.json'
$frontFile = $statusFile + '.front'
$stopFile = $statusFile + '.stop'
$errorFile = $statusFile + '.error'
$firstLine = 'OpenDive typed this 4821'
$secondLine = 'second line 7395'
# What every opendive run gets: its own settings folder, and no self-update in the middle of a test.
$childEnv = @{ OPENDIVE_HOME = $settingsDir; OPENDIVE_NO_UPDATE = '1'; NO_COLOR = '1' }
$windowProcess = $null
$windowErr = $null

function Invoke-OpenDive {
    param([string[]]$Arguments, [int]$TimeoutSeconds = 60)
    return (Invoke-Bounded -Exe $Exe -Arguments $Arguments -TimeoutSeconds $TimeoutSeconds -Environment $childEnv)
}

# The window's own record, or $null when it cannot be read within two seconds.
function Read-Window {
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        try {
            $text = [System.IO.File]::ReadAllText($statusFile)
            if ($text.Trim() -ne '') { return ($text | ConvertFrom-Json) }
        } catch { }
        Start-Sleep -Milliseconds 100
    }
    return $null
}

# Read the window's record until Until says yes or Seconds have passed.
function Wait-Window {
    param([scriptblock]$Until, [int]$Seconds)
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ($true) {
        $record = Read-Window
        if ($null -ne $record -and (& $Until $record)) {
            return [pscustomobject]@{ Met = $true; Record = $record }
        }
        $gone = ($null -ne $windowProcess -and $windowProcess.HasExited)
        if ($gone -or [DateTime]::UtcNow -ge $deadline) {
            return [pscustomobject]@{ Met = $false; Record = $record }
        }
        Start-Sleep -Milliseconds 200
    }
}

# In words: what the window's record says is in front.
function Get-FrontText {
    param($Record)
    if ($null -eq $Record) { return 'the test window stopped reporting' }
    if ($Record.foreground) { return 'the test window' }
    if ($Record.foregroundTitle -eq '' -and $Record.foregroundClass -eq '') { return 'no window at all' }
    return ('"{0}" (window class {1})' -f $Record.foregroundTitle, $Record.foregroundClass)
}

# Make sure the test window is the foreground window, asking it to come forward when it is not.
function Confirm-Front {
    $record = Read-Window
    if ($null -ne $record -and $record.foreground) { return $true }
    [System.IO.File]::WriteAllText($frontFile, 'front')
    $wait = Wait-Window -Seconds 10 -Until { param($w) $w.foreground }
    Remove-Item -LiteralPath $frontFile -Force -ErrorAction SilentlyContinue
    return $wait.Met
}

function Start-TestWindow {
    $shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    if (-not (Test-Path -LiteralPath $shell)) { $shell = 'powershell.exe' }
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $shell
    $info.Arguments = ConvertTo-ArgumentText @(
        '-NoProfile', '-NoLogo', '-NonInteractive', '-STA', '-ExecutionPolicy', 'Bypass',
        '-File', (Join-Path $PSScriptRoot 'test-window.ps1'),
        '-StatusFile', $statusFile, '-Title', $windowTitle, '-MaxSeconds', '900'
    )
    $info.UseShellExecute = $false
    # No console window for the shell that hosts the test window; the window itself still shows.
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $info
    [void]$process.Start()
    $process.StandardInput.Close()
    [void]$process.StandardOutput.ReadToEndAsync()
    $script:windowErr = $process.StandardError.ReadToEndAsync()
    return $process
}

function Stop-TestWindow {
    if ($null -eq $windowProcess) { return }
    try {
        if (-not $windowProcess.HasExited) {
            [System.IO.File]::WriteAllText($stopFile, 'stop')
            if (-not $windowProcess.WaitForExit(5000)) {
                $windowProcess.Kill()
                [void]$windowProcess.WaitForExit(5000)
            }
        }
    } catch { }
    $said = ''
    try { if ($null -ne $windowErr -and $windowErr.Wait(2000)) { $said = [string]$windowErr.Result } } catch { }
    if (Test-Path -LiteralPath $errorFile) { $said += "`n" + [System.IO.File]::ReadAllText($errorFile) }
    if ($said.Trim() -ne '') {
        Write-Section 'What the test window reported as errors'
        Write-Host $said.Trim()
        [System.IO.File]::WriteAllText((Join-Path $OutDir 'window-errors.txt'), $said, $utf8)
    }
}

# One reading of the screen: the text the model would get (for the log) and the same as JSON
# (for the checks). Snapshot is $null when the JSON reading failed.
function Get-Screen {
    param([string]$Name)
    $asText = Invoke-OpenDive @('state') 30
    Write-RunOutput ('opendive state ({0})' -f $Name) $asText (Join-Path $OutDir ('state-{0}.txt' -f $Name))
    $asJson = Invoke-OpenDive @('state', '--json') 30
    $snapshot = $null
    if ((-not $asJson.TimedOut) -and $asJson.ExitCode -eq 0) {
        [System.IO.File]::WriteAllText((Join-Path $OutDir ('state-{0}.json' -f $Name)), $asJson.StdOut, $utf8)
        try { $snapshot = $asJson.StdOut | ConvertFrom-Json } catch { $snapshot = $null }
    }
    if ($null -eq $snapshot) {
        Write-RunOutput ('opendive state --json ({0})' -f $Name) $asJson (Join-Path $OutDir ('state-{0}.txt' -f $Name))
    } elseif ($snapshot.truncated) {
        Write-Host ('note: this reading was cut short by its time limit ({0} elements listed)' -f @($snapshot.elements).Count)
    }
    return [pscustomobject]@{ Text = $asText; Json = $asJson; Snapshot = $snapshot }
}

# The element with this role and exactly this label, or $null.
function Find-Element {
    param($Snapshot, [string]$Role, [string]$Label)
    if ($null -eq $Snapshot) { return $null }
    foreach ($element in @($Snapshot.elements)) {
        if ($element.role -ceq $Role -and $element.label -ceq $Label) { return $element }
    }
    return $null
}

# Read the screen until Until says yes, at most Attempts times, one second apart. A first
# reading of a window can be cut short by the reader's 80 ms limit, so one reading is not
# taken as the answer; a reading that had to be repeated is reported as a warning.
function Wait-Screen {
    param([string]$Name, [scriptblock]$Until, [int]$Attempts = 5)
    $screen = $null
    for ($attempt = 1; $attempt -le $Attempts; $attempt++) {
        $screen = Get-Screen ('{0}-{1}' -f $Name, $attempt)
        if ($null -ne $screen.Snapshot -and (& $Until $screen.Snapshot)) {
            if ($attempt -gt 1) {
                Add-Warning ('opendive state showed what the test waited for only on reading {0} ({1})' -f $attempt, $Name)
            }
            return [pscustomobject]@{ Met = $true; Screen = $screen; Attempts = $attempt }
        }
        # A reading that had to be stopped is a hang, not a short reading: do not repeat it.
        if ($screen.Json.TimedOut) {
            return [pscustomobject]@{ Met = $false; Screen = $screen; Attempts = $attempt }
        }
        Start-Sleep -Milliseconds 1000
    }
    return [pscustomobject]@{ Met = $false; Screen = $screen; Attempts = $Attempts }
}

# Write the settings file: the mock model with one fixed reply, the same on every turn.
function Set-Reply {
    param([string[]]$Lines, [bool]$Overlay)
    $overlayText = 'false'
    if ($Overlay) { $overlayText = 'true' }
    $toml = @(
        ('overlay = {0}' -f $overlayText),
        'auto_update = false',
        'review = false',
        'max_turns = 4',
        '',
        '[provider]',
        'service = "mock"',
        'model = "ci-script"',
        '',
        '[provider.extra_body]',
        "replies = ['''"
    ) + $Lines + @("''']", '')
    [System.IO.File]::WriteAllText((Join-Path $settingsDir 'config.toml'), ($toml -join "`n"), $utf8)
}

# One `opendive run` with a fixed reply. Returns the finished run, or $null when the window
# could not be brought to the front (the run is then not started: it would act on another window).
function Invoke-Run {
    param([string]$Name, [string[]]$Reply, [string[]]$Flags, [string]$Task, [bool]$Overlay = $false)
    Write-Section ('Run: {0}' -f $Name)
    if (-not (Confirm-Front)) {
        Add-Check -Name ('{0}: the test window is in front' -f $Name) -Passed $false -Detail ('in front instead: {0}' -f (Get-FrontText (Read-Window)))
        return $null
    }
    Set-Reply -Lines $Reply -Overlay $Overlay
    Write-Host 'scripted reply:'
    foreach ($line in $Reply) { Write-Host ('  {0}' -f $line) }
    $arguments = @('run') + $Flags + @('--timing') + ($Task -split ' ')
    $run = Invoke-OpenDive $arguments 120
    Write-RunOutput ('opendive {0}' -f ($arguments -join ' ')) $run (Join-Path $OutDir ('run-{0}.txt' -f $Name))
    Add-Check -Name ('{0}: opendive run finished the task' -f $Name) -Passed ((-not $run.TimedOut) -and $run.ExitCode -eq 0) -Detail (Format-Ending $run)
    $after = Read-Window
    if ($null -ne $after -and -not $after.foreground) {
        Add-Warning ('after the run "{0}" the test window was no longer in front; in front: {1}' -f $Name, (Get-FrontText $after))
    }
    return $run
}

$failed = 1
try {
    Write-Section 'Where this runs'
    Write-Host ('program: {0}' -f $Exe)
    Write-Host ('output folder: {0}' -f $OutDir)
    Write-Host ('system: {0}, processor {1}, PowerShell {2}' -f [Environment]::OSVersion.VersionString, $env:PROCESSOR_ARCHITECTURE, $PSVersionTable.PSVersion)
    Write-Host ('session {0}, interactive: {1}' -f [System.Diagnostics.Process]::GetCurrentProcess().SessionId, [Environment]::UserInteractive)

    # The scripted model is in the settings file from the first call on, so nothing below can
    # pick a real model service from the environment of the person running this.
    Set-Reply -Lines @('done "nothing to do"') -Overlay $false

    $version = Invoke-OpenDive @('--version') 30
    Write-RunOutput 'opendive --version' $version
    Add-Check -Name 'the program starts' -Passed ((-not $version.TimedOut) -and $version.ExitCode -eq 0 -and $version.StdOut -match '^opendive \d') -Detail (Format-Ending $version)

    Write-Section 'Test window'
    $windowProcess = Start-TestWindow
    # A cold start compiles the window's small helper first, so this can take a while.
    $opened = Wait-Window -Seconds 90 -Until { param($w) $w.ready }
    if (-not $opened.Met) {
        $why = 'no status file after 90 s'
        if ($windowProcess.HasExited) { $why = 'its process ended with exit code {0}' -f $windowProcess.ExitCode }
        Add-Check -Name 'the test window opens' -Passed $false -Detail $why
    } else {
        Add-Check -Name 'the test window opens' -Passed $true
        Write-Host ('window record: {0}' -f ($opened.Record | ConvertTo-Json -Compress))
        $inFront = Confirm-Front
        Add-Check -Name 'the test window is the foreground window' -Passed $inFront -Detail ('in front instead: {0}. Without a signed-in desktop session nothing can be in front.' -f (Get-FrontText (Read-Window)))

        # ---- reading ---------------------------------------------------------------------
        Write-Section 'opendive state: the window as the model would read it'
        $seen = Wait-Screen -Name 'start' -Until {
            param($s)
            ($s.window -ceq $windowTitle) -and
            ($null -ne (Find-Element $s 'TextField' 'Smoke input')) -and
            ($null -ne (Find-Element $s 'Button' 'Count')) -and
            ($null -ne (Find-Element $s 'Button' 'Clear box')) -and
            ($null -ne (Find-Element $s 'Text' 'Clicks: 0'))
        }
        $start = $seen.Screen.Snapshot
        Add-Check -Name 'opendive state reads the screen' -Passed ($null -ne $start) -Detail ('{0}. {1}' -f (Format-Ending $seen.Screen.Json), (ConvertTo-OneLine $seen.Screen.Json.StdErr))
        if ($null -ne $start) {
            Add-Check -Name 'state names the window' -Passed ($start.window -ceq $windowTitle) -Detail ('it read the window "{0}" of the app "{1}"' -f $start.window, $start.app)
            Add-Check -Name 'state lists the text box' -Passed ($null -ne (Find-Element $start 'TextField' 'Smoke input')) -Detail 'no element with role TextField and label "Smoke input"'
            Add-Check -Name 'state lists both buttons' -Passed (($null -ne (Find-Element $start 'Button' 'Count')) -and ($null -ne (Find-Element $start 'Button' 'Clear box'))) -Detail 'no Button "Count" or no Button "Clear box"'
            Add-Check -Name 'state lists the label' -Passed ($null -ne (Find-Element $start 'Text' 'Clicks: 0')) -Detail 'no element with role Text and label "Clicks: 0"'
        }

        Write-Section 'opendive doctor --no-model'
        $doctor = Invoke-OpenDive @('doctor', '--no-model') 60
        Write-RunOutput 'opendive doctor --no-model' $doctor (Join-Path $OutDir 'doctor.txt')
        Add-Check -Name 'doctor finds nothing to fix' -Passed ((-not $doctor.TimedOut) -and $doctor.ExitCode -eq 0 -and $doctor.StdOut.Contains('Everything is ready')) -Detail (Format-Ending $doctor)
        Add-Check -Name 'doctor reads the window in front' -Passed ($doctor.StdOut.Contains($windowTitle)) -Detail 'its "Screen read" line does not name the test window'

        # ---- typing ----------------------------------------------------------------------
        $run = Invoke-Run -Name 'type' -Task 'type the first test line' -Flags @('--no-overlay', '--no-review') -Reply @(
            ('type field "Smoke input" "{0}"' -f $firstLine),
            'done "typed"'
        )
        if ($null -ne $run) {
            $typed = Wait-Window -Seconds 5 -Until { param($w) $w.text -ceq $firstLine }
            $got = ''
            if ($null -ne $typed.Record) { $got = $typed.Record.text }
            Add-Check -Name 'type: the text box holds the line' -Passed $typed.Met -Detail ('the window says its text box holds "{0}", expected "{1}"' -f $got, $firstLine)
            $shown = Wait-Screen -Name 'after-type' -Until {
                param($s)
                $field = Find-Element $s 'TextField' 'Smoke input'
                ($null -ne $field) -and ($field.value -ceq $firstLine)
            }
            Add-Check -Name 'type: state shows the line in the text box' -Passed $shown.Met -Detail ('after {0} readings no TextField "Smoke input" with value "{1}"' -f $shown.Attempts, $firstLine)
        }

        # ---- clicking --------------------------------------------------------------------
        $before = Read-Window
        $run = Invoke-Run -Name 'click' -Task 'press the Count button' -Flags @('--no-overlay', '--no-review') -Reply @(
            'click btn "Count"',
            'done "clicked"'
        )
        if ($null -ne $run -and $null -ne $before) {
            $want = [int]$before.clicks + 1
            $clicked = Wait-Window -Seconds 5 -Until { param($w) [int]$w.clicks -ge $want }
            $got = -1
            if ($null -ne $clicked.Record) { $got = [int]$clicked.Record.clicks }
            Add-Check -Name 'click: the button was pressed once' -Passed ($got -eq $want) -Detail ('the window counted {0} presses, expected {1}' -f $got, $want)
            $wantLabel = 'Clicks: {0}' -f $want
            $shown = Wait-Screen -Name 'after-click' -Until { param($s) $null -ne (Find-Element $s 'Text' $wantLabel) }
            Add-Check -Name 'click: state shows the new label' -Passed $shown.Met -Detail ('after {0} readings no Text "{1}"' -f $shown.Attempts, $wantLabel)
        }

        # ---- a press, then typing into a box that lost the keyboard ------------------------
        $run = Invoke-Run -Name 'clear-and-type' -Task 'clear the box and type the second test line' -Flags @('--no-overlay', '--no-review') -Reply @(
            'click btn "Clear box"',
            ('type field "Smoke input" "{0}"' -f $secondLine),
            'done "typed again"'
        )
        if ($null -ne $run) {
            $typed = Wait-Window -Seconds 5 -Until { param($w) $w.text -ceq $secondLine }
            $got = ''
            if ($null -ne $typed.Record) { $got = $typed.Record.text }
            Add-Check -Name 'clear-and-type: the text box holds only the second line' -Passed $typed.Met -Detail ('the window says its text box holds "{0}", expected "{1}"' -f $got, $secondLine)
            $shown = Wait-Screen -Name 'after-clear-and-type' -Until {
                param($s)
                $field = Find-Element $s 'TextField' 'Smoke input'
                ($null -ne $field) -and ($field.value -ceq $secondLine)
            }
            Add-Check -Name 'clear-and-type: state shows the second line' -Passed $shown.Met -Detail ('after {0} readings no TextField "Smoke input" with value "{1}"' -f $shown.Attempts, $secondLine)
        }

        # ---- the fastest speed: a press through the accessibility interface ----------------
        $before = Read-Window
        $run = Invoke-Run -Name 'fastest' -Task 'press the Count button' -Flags @('--no-overlay', '--no-review', '--speed', 'fastest') -Reply @(
            'click btn "Count"',
            'done "clicked"'
        )
        if ($null -ne $run -and $null -ne $before) {
            $want = [int]$before.clicks + 1
            $clicked = Wait-Window -Seconds 5 -Until { param($w) [int]$w.clicks -ge $want }
            $got = -1
            if ($null -ne $clicked.Record) { $got = [int]$clicked.Record.clicks }
            Add-Check -Name 'fastest: the button was pressed once' -Passed ($got -eq $want) -Detail ('the window counted {0} presses, expected {1}' -f $got, $want)
            if ($null -ne $clicked.Record -and [int]$clicked.Record.mouseClicks -gt [int]$before.mouseClicks) {
                Add-Warning 'at --speed fastest the press arrived as a mouse click: the direct press did not work here and OpenDive fell back to the mouse'
            }
        }

        # ---- the overlay on: it must show without taking the keyboard or the click ---------
        $before = Read-Window
        $run = Invoke-Run -Name 'overlay' -Task 'press the Count button' -Flags @('--no-review') -Overlay $true -Reply @(
            'click btn "Count"',
            'done "clicked"'
        )
        if ($null -ne $run -and $null -ne $before) {
            $want = [int]$before.clicks + 1
            $clicked = Wait-Window -Seconds 5 -Until { param($w) [int]$w.clicks -ge $want }
            $got = -1
            if ($null -ne $clicked.Record) { $got = [int]$clicked.Record.clicks }
            Add-Check -Name 'overlay: the button was pressed once' -Passed ($got -eq $want) -Detail ('the window counted {0} presses, expected {1}' -f $got, $want)
            $said = $run.StdOut + $run.StdErr
            Add-Check -Name 'overlay: the overlay started' -Passed (-not $said.Contains('overlay unavailable')) -Detail 'opendive said the overlay is unavailable and went on without it'
        }

        Write-Section 'The window at the end'
        $last = Read-Window
        if ($null -ne $last) {
            $lastJson = $last | ConvertTo-Json
            Write-Host $lastJson
            [System.IO.File]::WriteAllText((Join-Path $OutDir 'window.json'), $lastJson, $utf8)
        }
    }
    $failed = Complete-Checks 'Live desktop test (Windows)'
} finally {
    Stop-TestWindow
    Remove-Item -LiteralPath $settingsDir -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failed -gt 0) { exit 1 }
exit 0
