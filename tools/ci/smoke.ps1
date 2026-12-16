# The smoke test for Windows: what a built opendive.exe must do on any machine. It touches
# nothing real: no window is read, no key is pressed, the mouse is not moved.
#
# Usage (PowerShell 7 or Windows PowerShell 5.1):
#   pwsh tools\ci\smoke.ps1 [-Exe target\debug\opendive.exe]
#
# It runs, each with a time limit:
#   --version
#   models
#   bench --floor    every scripted practice task must pass
#   update --check   asks the release page whether a newer version exists (needs the network)
# The same checks for macOS are in smoke.sh. The test that drives a real window is
# live-windows.ps1.
#
# Invariants: OPENDIVE_HOME is a fresh folder, so no real settings or saved keys are read; all
# checks run even after one fails; the exit code is 1 when any check failed and 2 when the
# program was not found. Plain ASCII only (see lib.ps1).
param(
    [string]$Exe = ''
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

$settingsDir = Join-Path ([System.IO.Path]::GetTempPath()) ('opendive-smoke-' + [Guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Force -Path $settingsDir)
$childEnv = @{ OPENDIVE_HOME = $settingsDir; OPENDIVE_NO_UPDATE = '1'; NO_COLOR = '1' }

function Invoke-OpenDive {
    param([string[]]$Arguments, [int]$TimeoutSeconds = 60)
    return (Invoke-Bounded -Exe $Exe -Arguments $Arguments -TimeoutSeconds $TimeoutSeconds -Environment $childEnv)
}

$failed = 1
try {
    Write-Section 'opendive --version'
    $version = Invoke-OpenDive @('--version') 30
    Write-RunOutput 'opendive --version' $version
    Add-Check -Name '--version prints the version' -Passed ((-not $version.TimedOut) -and $version.ExitCode -eq 0 -and $version.StdOut -match '^opendive \d') -Detail (Format-Ending $version)

    Write-Section 'opendive models'
    $models = Invoke-OpenDive @('models') 30
    Write-RunOutput 'opendive models' $models
    Add-Check -Name 'models lists the model services' -Passed ((-not $models.TimedOut) -and $models.ExitCode -eq 0 -and $models.StdOut.Contains('openai')) -Detail (Format-Ending $models)

    Write-Section 'opendive bench --floor'
    $bench = Invoke-OpenDive @('bench', '--floor') 180
    Write-RunOutput 'opendive bench --floor' $bench
    Add-Check -Name 'bench --floor exits with 0' -Passed ((-not $bench.TimedOut) -and $bench.ExitCode -eq 0) -Detail (Format-Ending $bench)
    # The same again as JSON, so the count does not depend on how the console shows a check mark.
    $benchJson = Invoke-OpenDive @('bench', '--floor', '--json') 180
    $rows = @()
    try { $rows = @(($benchJson.StdOut | ConvertFrom-Json).floor) } catch { $rows = @() }
    $bad = @($rows | Where-Object { -not $_.passed })
    $names = ''
    try { $names = @($bad | ForEach-Object { '{0} ({1})' -f $_.scenario, $_.why }) -join '; ' } catch { $names = ('{0} failed' -f $bad.Count) }
    if ($rows.Count -eq 0) {
        Write-RunOutput 'opendive bench --floor --json' $benchJson
        $names = 'no practice task was reported'
    }
    Add-Check -Name ('every scripted practice task passes ({0} tasks)' -f $rows.Count) -Passed ($rows.Count -gt 0 -and $bad.Count -eq 0) -Detail $names

    Write-Section 'opendive update --check'
    # The one check that needs the network, so it gets three tries.
    $update = $null
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $update = Invoke-OpenDive @('update', '--check') 60
        Write-RunOutput ('opendive update --check (try {0})' -f $attempt) $update
        if ((-not $update.TimedOut) -and $update.ExitCode -eq 0) { break }
        Start-Sleep -Seconds 5
    }
    Add-Check -Name 'update --check gets an answer' -Passed ((-not $update.TimedOut) -and $update.ExitCode -eq 0) -Detail ('{0}. {1}' -f (Format-Ending $update), (ConvertTo-OneLine $update.StdErr))

    $failed = Complete-Checks 'Smoke test (Windows)'
} finally {
    Remove-Item -LiteralPath $settingsDir -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failed -gt 0) { exit 1 }
exit 0
