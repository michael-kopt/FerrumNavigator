# Runs the live suites on this computer. They take the keyboard, the mouse and
# the screen for about 15 minutes; run-vm.ps1 does it in a virtual machine.
#   pwsh -STA -File scripts\live\run-all.ps1 [-Exe <path>] [-Names m2,copy] [-WinRar <folder>]
param([string]$Exe, [string[]]$Names, [string]$WinRar)
. (Join-Path $PSScriptRoot 'guard.ps1')
. (Join-Path $PSScriptRoot 'suites.ps1')
if (-not $Exe) { $Exe = Join-Path $PSScriptRoot '..\..\dist\dev\fn.exe' }
$Exe = (Resolve-Path $Exe).Path
$Names = if ($Names) { @($Names -split ',') } else { $Suites }
$total = 0
foreach ($name in $Names) {
    Write-Host "== $name"
    $more = @(Get-SuiteArguments $name $TestRoot.TrimEnd('\') $WinRar)
    & pwsh -STA -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "verify-$name.ps1") -Exe $Exe @more |
        Where-Object { $_ -match '^(FAIL|\d+ failure|failures:)' }
    $total += $LASTEXITCODE
}
# Settings files the app wrote during the runs.
Remove-Item "$TestWork\ferrum-*.ini*" -Force -ErrorAction SilentlyContinue
Write-Host "total failures: $total"
exit $total
