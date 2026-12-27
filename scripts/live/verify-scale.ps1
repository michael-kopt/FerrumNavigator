# No line between names and extensions in Dark, with the display scaled up.
# Changes the scaling of the display and puts it back: only for the virtual
# machine (run-vm.ps1 -Names scale).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
if ($env:COMPUTERNAME -ne 'W11TEST') { throw 'only in the virtual machine' }
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing
Add-Type 'using System;using System.Runtime.InteropServices;public static class Z{[DllImport("user32.dll")]public static extern bool SystemParametersInfoW(uint a,int b,IntPtr c,uint d);[DllImport("user32.dll")]public static extern uint GetDpiForWindow(IntPtr h);}'
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'scale-fixture'; $out = Join-Path $TestRoot 'out'
New-Item -ItemType Directory "$fx\left\folder", "$fx\right" -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.log', 'a rather long name that does not fit into the column at all, whatever its width may be.txt') { Set-Content "$fx\left\$n" 'x' }
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-scale-$PID.ini"
Set-Content $env:FERRUM_SETTINGS "version=1`ntheme=dark`nfull_names=1`nend`n"
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
$ErrorActionPreference = 'Stop'
try {
foreach ($step in 1, 2, 3, 4) {
    [void][Z]::SystemParametersInfoW(0x9F, $step, [IntPtr]::Zero, 1); Start-Sleep -Milliseconds 2000
    Launch @("`"$fx\left`"", "`"$fx\right`""); $main = $script:main; $listL = $script:listL
    foreach ($try in 1..10) { if ([W]::Front($main)) { break }; Start-Sleep -Milliseconds 300 }
    $dpi = [Z]::GetDpiForWindow($main); Start-Sleep -Milliseconds 700
    $m = Rect $main; $b = [Drawing.Bitmap]::new($m.R - $m.L, $m.B - $m.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($m.L, $m.T, 0, 0, $b.Size); $g.Dispose()
    $li = Rect $listL; $end = $li.L - $m.L + 2 + [int][W]::SendMessage($listL, 0x101D, [IntPtr]0, [IntPtr]0)
    $next = $end + [int][W]::SendMessage($listL, 0x101D, [IntPtr]1, [IntPtr]0); $y = $li.T - $m.T + [int](($li.B - $li.T) * 0.7); $back = $b.GetPixel($end - 40, $y).ToArgb()
    $wrong = @(($end - 12)..($end + 12) | Where-Object { $b.GetPixel($_, $y).ToArgb() -ne $back } | ForEach-Object { $_ - $end })
    $there = @(($next - 12)..($next + 12) | Where-Object { $b.GetPixel($_, $y).ToArgb() -ne $back } | ForEach-Object { $_ - $next })
    Check "at $([int]($dpi / 0.96))% no line after the names, but one after the extensions" ($wrong.Count -eq 0 -and $there.Count -gt 0) "after names: $wrong; after extensions: $there"
    Write-Host "INFO line after the extensions at $there"
    $b.Save("$out\scale-$step.png"); $b.Dispose(); Quit
}
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" } finally {
    if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
    [void][Z]::SystemParametersInfoW(0x9F, 0, [IntPtr]::Zero, 1); Start-Sleep -Milliseconds 1500
    Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
    Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
}
exit $failures
