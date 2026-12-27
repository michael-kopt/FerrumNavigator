# Changes files outside fn.exe and checks the panels follow.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class V {
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, StringBuilder l);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr h, uint c);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
    public static string Text(IntPtr h) { var b = new StringBuilder(1024); SendText(h, 0x0D, (IntPtr)1024, b); return b.ToString().Trim(); }
}
'@
$failures = 0
function Check($name, $ok, $detail) {
    if ($ok) { Write-Host "PASS $name" } else { Write-Host "FAIL $name : $detail"; $script:failures++ }
}
function WaitFor($what, [scriptblock]$condition, $timeoutMs = 3000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while (-not (& $condition) -and $sw.ElapsedMilliseconds -lt $timeoutMs) { Start-Sleep -Milliseconds 10 }
    $sw.ElapsedMilliseconds
}

$work = Join-Path $Root 'watch-live'
Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $work | Out-Null
'a.txt', 'c.txt', 'e.txt' | ForEach-Object { Set-Content (Join-Path $work $_) 'x' }
New-Item -ItemType Directory (Join-Path $work 'gone') | Out-Null

# Settings of its own, empty: no saved tabs or window placement.
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-verify-$PID.ini"
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
$p = Start-Process $Exe -ArgumentList "`"$work`"", "`"$work\gone`"" -PassThru
Start-Sleep -Milliseconds 1200
$p.Refresh()
$children = @(); $c = [V]::GetWindow($p.MainWindowHandle, 5)
while ($c -ne [IntPtr]::Zero) { $children += $c; $c = [V]::GetWindow($c, 2) }
function Ctl([int]$part, [int]$side) { [V]::GetDlgItem($p.MainWindowHandle, 100 + $part * 10 + $side) }
$pathL, $list, $statusL = (0..2 | ForEach-Object { Ctl $_ 0 })
$pathR, $listR, $statusR = (0..2 | ForEach-Object { Ctl $_ 1 })
function Count { [int][V]::SendMessage($list, 0x1004, 0, 0) }
function Focused { [int][V]::SendMessage($list, 0x100C, [IntPtr]-1, [IntPtr]1) }
function Selected { [int][V]::SendMessage($list, 0x1032, 0, 0) }
function Key([int]$k) { [V]::SendMessage($list, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null }

# Rows: .., gone, a.txt, c.txt, e.txt
Check 'initial rows' ((Count) -eq 5) "count=$(Count)"
Key 0x28; Key 0x28; Key 0x2D        # cursor to a.txt, mark it -> cursor c.txt (row 3)
Check 'cursor on c.txt, a.txt marked' ((Focused) -eq 3 -and (Selected) -eq 1) "focused=$(Focused) selected=$(Selected)"

Set-Content (Join-Path $work 'b.txt') 'new'
$ms = WaitFor 'create' { (Count) -eq 6 }
Check "created file appears ($ms ms)" ((Count) -eq 6) "count=$(Count)"
Check 'cursor follows c.txt to row 4' ((Focused) -eq 4) "focused=$(Focused)"
Check 'mark stays on a.txt' ((Selected) -eq 1) "selected=$(Selected)"

Remove-Item (Join-Path $work 'e.txt')
$ms = WaitFor 'delete' { (Count) -eq 5 }
Check "deleted file disappears ($ms ms)" ((Count) -eq 5) "count=$(Count)"

Rename-Item (Join-Path $work 'c.txt') 'z.txt'
$ms = WaitFor 'rename' { [V]::Text($statusL) -match '4 files' -and (Focused) -ne 4 -or $false }
Start-Sleep -Milliseconds 500
# c.txt (under the cursor) was renamed away: the cursor keeps its row.
Check "renamed file moves; cursor keeps its row" ((Count) -eq 5 -and (Focused) -eq 4) "count=$(Count) focused=$(Focused)"

[IO.File]::WriteAllBytes((Join-Path $work 'a.txt'), [byte[]]::new(5000))
$ms = WaitFor 'modify' { [V]::Text($statusL) -match '4\.9 KB of' }
Check "size change of a marked file updates the status ($ms ms)" ([V]::Text($statusL) -match '4\.9 KB of') "status='$([V]::Text($statusL))'"

# A burst larger than the per-name limit is applied as one re-listing.
1..2000 | ForEach-Object { [IO.File]::WriteAllBytes((Join-Path $work "bulk$_.dat"), [byte[]]::new(0)) }
$ms = WaitFor 'burst' { (Count) -eq 2005 } 5000
Check "2,000-file burst appears ($ms ms)" ((Count) -eq 2005) "count=$(Count)"
Check 'mark survives the burst' ((Selected) -eq 1) "selected=$(Selected)"

# Deleting the folder shown on the right reports it instead of showing stale rows.
Remove-Item (Join-Path $work 'gone') -Recurse -Force
$ms = WaitFor 'lost' { [V]::Text($statusR) -match 'Cannot read' }
Check "deleted location is reported ($ms ms)" ([V]::Text($statusR) -match 'Cannot read') "status='$([V]::Text($statusR))'"
$rowsRight = [int][V]::SendMessage($listR, 0x1004, 0, 0)
Check 'deleted location shows only ..' ($rowsRight -eq 1) "rows=$rowsRight"

$p.CloseMainWindow() | Out-Null
if (-not $p.WaitForExit(5000)) { $p.Kill(); Check 'clean exit' $false 'hung' } else { Check 'clean exit' ($p.ExitCode -eq 0) "code=$($p.ExitCode)" }
Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
"failures: $failures"
exit $failures
