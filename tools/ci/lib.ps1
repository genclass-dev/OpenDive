# Helpers shared by the Windows CI scripts in this folder. Load them with:
#   . (Join-Path $PSScriptRoot 'lib.ps1')
#
# Runs in Windows PowerShell 5.1 and in PowerShell 7. Keep every .ps1 file in this folder plain
# ASCII: Windows PowerShell reads a script that has no byte order mark in the system code page.
#
# Invariants:
# - A program is started without a console window of its own. A new window would take the
#   foreground away from the window under test.
# - A program gets an empty standard input and a time limit. When the limit runs out the
#   program is stopped and the result says so. Nothing here waits without a limit.
# - A check is recorded, not thrown: a script runs every check it can and reports all of them.

$script:CiChecks = New-Object System.Collections.ArrayList
$script:CiWarnings = New-Object System.Collections.ArrayList
$script:CiUtf8 = New-Object System.Text.UTF8Encoding($false)

function Test-InActions {
    return ($env:GITHUB_ACTIONS -eq 'true')
}

# The job log shows the check marks and dots the program prints only when the console speaks
# UTF-8. Only done on GitHub, so a person's own terminal is left as it was. A host without a
# console refuses the change, which is fine.
if (Test-InActions) {
    try { [Console]::OutputEncoding = $script:CiUtf8 } catch { }
}

function ConvertTo-OneLine {
    param([string]$Text)
    if ($null -eq $Text) { return '' }
    return ($Text -replace '[\r\n]+', ' ').Trim()
}

# Text for a GitHub annotation: one line, with the characters the log command reserves escaped.
function ConvertTo-AnnotationText {
    param([string]$Text, [switch]$Property)
    $line = (ConvertTo-OneLine $Text) -replace '%', '%25'
    if ($Property) { $line = ($line -replace ':', '%3A') -replace ',', '%2C' }
    return $line
}

# Join arguments into one command line that the C runtime splits back into the same arguments:
# an argument with a space or a quote is quoted, a quote gets a backslash, and backslashes in
# front of a quote are doubled.
function ConvertTo-ArgumentText {
    param([string[]]$Arguments)
    $parts = @()
    foreach ($argument in $Arguments) {
        if ($argument -eq '' -or $argument -match '[\s"]') {
            $escaped = $argument -replace '(\\*)"', '$1$1\"'
            $escaped = $escaped -replace '(\\+)$', '$1$1'
            $parts += '"' + $escaped + '"'
        } else {
            $parts += $argument
        }
    }
    return ($parts -join ' ')
}

# Start a program, wait for it for at most TimeoutSeconds, and return what it printed.
# The result has ExitCode (-1 when it was stopped), TimedOut, StdOut, StdErr and Seconds.
function Invoke-Bounded {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @(),
        [int]$TimeoutSeconds = 60,
        [hashtable]$Environment = @{}
    )
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $Exe
    $info.Arguments = ConvertTo-ArgumentText $Arguments
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = $script:CiUtf8
    $info.StandardErrorEncoding = $script:CiUtf8
    foreach ($key in $Environment.Keys) {
        $info.EnvironmentVariables[[string]$key] = [string]$Environment[$key]
    }

    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $info
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    [void]$process.Start()
    $process.StandardInput.Close()
    # Both streams are read while the program runs, so a full pipe can never block it.
    $outTask = $process.StandardOutput.ReadToEndAsync()
    $errTask = $process.StandardError.ReadToEndAsync()
    $timedOut = -not $process.WaitForExit($TimeoutSeconds * 1000)
    if ($timedOut) {
        try { $process.Kill() } catch { }
        [void]$process.WaitForExit(5000)
    }
    $outText = ''
    $errText = ''
    try { if ($outTask.Wait(5000)) { $outText = [string]$outTask.Result } } catch { }
    try { if ($errTask.Wait(5000)) { $errText = [string]$errTask.Result } } catch { }
    $code = -1
    if (-not $timedOut) { $code = $process.ExitCode }
    $watch.Stop()
    $process.Dispose()
    return [pscustomobject]@{
        ExitCode = $code
        TimedOut = $timedOut
        StdOut   = $outText
        StdErr   = $errText
        Seconds  = [math]::Round($watch.Elapsed.TotalSeconds, 1)
    }
}

# How a result ended, in words: "exit 0", "exit 101 (a Rust panic)", "stopped after the time limit".
function Format-Ending {
    param($Result)
    if ($Result.TimedOut) { return 'stopped after the time limit' }
    $code = [int]$Result.ExitCode
    if ($code -eq 101) { return 'exit 101 (a Rust panic)' }
    if ($code -lt 0 -or $code -gt 255) { return ('exit 0x{0:X8} (the program crashed)' -f $code) }
    return ('exit {0}' -f $code)
}

# True when the program ended by itself with an ordinary exit code.
function Test-CleanEnding {
    param($Result)
    if ($Result.TimedOut) { return $false }
    $code = [int]$Result.ExitCode
    return ($code -ge 0 -and $code -le 255 -and $code -ne 101)
}

function Write-Section {
    param([string]$Title)
    Write-Host ''
    Write-Host ('=== {0} ===' -f $Title)
}

# Print a finished program's output in the log, and keep a copy in LogFile when one is named.
function Write-RunOutput {
    param([string]$Title, $Result, [string]$LogFile = '')
    $head = '--- {0}: {1}, {2} s' -f $Title, (Format-Ending $Result), $Result.Seconds
    $lines = @($head)
    if ($Result.StdOut.Trim() -ne '') { $lines += $Result.StdOut.TrimEnd() }
    if ($Result.StdErr.Trim() -ne '') {
        $lines += '--- standard error'
        $lines += $Result.StdErr.TrimEnd()
    }
    foreach ($line in $lines) { Write-Host $line }
    if ($LogFile -ne '') {
        [System.IO.File]::AppendAllText($LogFile, (($lines -join "`n") + "`n"), $script:CiUtf8)
    }
}

function Add-Check {
    param([string]$Name, [bool]$Passed, [string]$Detail = '')
    [void]$script:CiChecks.Add([pscustomobject]@{ Name = $Name; Passed = $Passed; Detail = $Detail })
    if ($Passed) {
        Write-Host ('PASS  {0}' -f $Name)
    } else {
        Write-Host ('FAIL  {0}: {1}' -f $Name, $Detail)
        if (Test-InActions) {
            Write-Host ('::error title={0}::{1}' -f (ConvertTo-AnnotationText $Name -Property), (ConvertTo-AnnotationText $Detail))
        }
    }
}

function Add-Warning {
    param([string]$Message)
    [void]$script:CiWarnings.Add($Message)
    Write-Host ('WARN  {0}' -f $Message)
    if (Test-InActions) {
        Write-Host ('::warning::{0}' -f (ConvertTo-AnnotationText $Message))
    }
}

# Print every recorded check, add them to the job summary on GitHub, and return how many failed.
function Complete-Checks {
    param([string]$Title)
    $failed = @($script:CiChecks | Where-Object { -not $_.Passed }).Count
    $total = $script:CiChecks.Count
    Write-Section ('{0}: {1} of {2} checks passed' -f $Title, ($total - $failed), $total)
    foreach ($check in $script:CiChecks) {
        if ($check.Passed) {
            Write-Host ('  pass  {0}' -f $check.Name)
        } else {
            Write-Host ('  FAIL  {0}: {1}' -f $check.Name, $check.Detail)
        }
    }
    foreach ($warning in $script:CiWarnings) { Write-Host ('  warn  {0}' -f $warning) }

    if ($env:GITHUB_STEP_SUMMARY) {
        $md = @()
        $md += ('### {0}: {1} of {2} checks passed' -f $Title, ($total - $failed), $total)
        $md += ''
        $md += '| check | result | detail |'
        $md += '| --- | --- | --- |'
        foreach ($check in $script:CiChecks) {
            $result = 'pass'
            if (-not $check.Passed) { $result = '**FAIL**' }
            $detail = (ConvertTo-OneLine $check.Detail) -replace '\|', '/'
            $md += ('| {0} | {1} | {2} |' -f $check.Name, $result, $detail)
        }
        foreach ($warning in $script:CiWarnings) {
            $md += ''
            $md += ('Warning: {0}' -f ((ConvertTo-OneLine $warning) -replace '\|', '/'))
        }
        try {
            [System.IO.File]::AppendAllText($env:GITHUB_STEP_SUMMARY, (($md -join "`n") + "`n`n"), $script:CiUtf8)
        } catch { }
    }
    return $failed
}
