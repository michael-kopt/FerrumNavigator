# Drives fn.exe with key messages and checks the results through list-view
# messages. Usage: verify-m1.ps1 -Exe path -Fixture dir
param([string]$Exe, [string]$Fixture)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Fixture
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class V {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr p, IntPtr a, string c, string t);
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

# Settings of its own, empty: no saved tabs or window placement.
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-verify-$PID.ini"
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
$p = Start-Process $Exe -ArgumentList "`"$Fixture`"", "`"$TestFixtures\right`"" -PassThru
Start-Sleep -Milliseconds 1500
$p.Refresh()
$main = $p.MainWindowHandle
# Children in creation order: L-path, L-list, L-status, R-path, R-list, R-status.
# (Statics use a versioned class under common controls v6, so walk the
# children instead of looking them up by class name.)
$children = @(); $c = [V]::GetWindow($main, 5)   # GW_CHILD
while ($c -ne [IntPtr]::Zero) { $children += $c; $c = [V]::GetWindow($c, 2) }  # GW_HWNDNEXT
function Ctl([int]$part, [int]$side) { [V]::GetDlgItem($main, 100 + $part * 10 + $side) }
$pathL, $listL, $statusL = (0..2 | ForEach-Object { Ctl $_ 0 })
$pathR, $listR, $statusR = (0..2 | ForEach-Object { Ctl $_ 1 })
$lists = @($listL, $listR)

function Key($side, [int[]]$keys) {
    foreach ($k in $keys) {
        [V]::SendMessage($lists[$side], 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null
    }
}
function Count($side) { [int][V]::SendMessage($lists[$side], 0x1004, 0, 0) }          # LVM_GETITEMCOUNT
function Focused($side) { [int][V]::SendMessage($lists[$side], 0x100C, [IntPtr]-1, [IntPtr]1) }  # LVNI_FOCUSED
function Selected($side) { [int][V]::SendMessage($lists[$side], 0x1032, 0, 0) }       # LVM_GETSELECTEDCOUNT
function WaitStatus($side, $timeoutMs = 10000) {
    $h = @($statusL, $statusR)[$side]; $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([V]::Text($h) -match 'loading' -and $sw.ElapsedMilliseconds -lt $timeoutMs) { Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 100
}

WaitStatus 0
Check 'left shows 100,000 files plus folders and ..' ((Count 0) -eq 100021) "count=$(Count 0)"
Check 'right shows the right fixture' ([V]::Text($pathR) -eq "$TestFixtures\right") "path='$([V]::Text($pathR))'"
$windowsRows = Count 1

# Rapidly change folders on the right while the left reloads 100k entries.

[V]::SendMessage($lists[0], 0x100, [IntPtr]0x08, [IntPtr]1) | Out-Null   # Backspace: left goes to parent
[V]::SendMessage($lists[0], 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null   # Enter: back into fixture (cursor restored on it)
for ($i = 0; $i -lt 25; $i++) { Key 1 @(0x28, 0x0D, 0x08) }               # Down, Enter, Backspace x25
WaitStatus 1; WaitStatus 0
# Keys act on the rows already shown, so where the burst ends depends on
# timing; what must hold is that the panel shows exactly that location.
$endPath = [V]::Text($pathR)
$listed = @(Get-ChildItem -LiteralPath $endPath -Force -ErrorAction SilentlyContinue).Count
$parentRow = if ($endPath -match '^[A-Za-z]:\\$') { 0 } else { 1 }
Check "right rows match the listing of $endPath after 25 rapid cycles (no late batches mixed in)" ((Count 1) -eq $listed + $parentRow) "count=$(Count 1) expected=$($listed + $parentRow)"

# Deterministic: enter the folder on row 3, wait, go back, wait.
Key 1 @(0x24, 0x28, 0x28, 0x28, 0x0D); WaitStatus 1
Key 1 @(0x08); WaitStatus 1
Check 'right ends where it started after a waited enter/back' ([V]::Text($pathR) -eq $endPath) "path='$([V]::Text($pathR))'"
Check 'right cursor restored on the folder it left (row 3)' ((Focused 1) -eq 3) "focused=$(Focused 1)"
Check 'left reloaded fixture fully' ((Count 0) -eq 100021) "count=$(Count 0)"
Check 'left path is the fixture' ([V]::Text($pathL) -eq $Fixture) "path='$([V]::Text($pathL))'"

# Marks: Home, Down x21 (first file), Insert x5 -> 5 marked, mirrored as native selection.
Key 0 @(0x24); Key 0 (@(0x28) * 21); Key 0 (@(0x2D) * 5)
Check 'five marks mirrored into native selection' ((Selected 0) -eq 5) "selected=$(Selected 0)"
Check 'cursor advanced past marks (row 26)' ((Focused 0) -eq 26) "focused=$(Focused 0)"
Check 'status reports marks' ([V]::Text($statusL) -match '5 of 100,000 files') "status='$([V]::Text($statusL))'"

# Sort by size twice (descending) with Ctrl held via keybd state is not
# possible with SendMessage; use column clicks instead (LVN_COLUMNCLICK is
# generated by the header). Simulate by clicking: skipped here, covered by
# core tests. Re-check marks survive a refresh (Ctrl+R needs Ctrl) - skipped.

# Page Down / End / Home.
Key 0 @(0x22)
$afterPage = Focused 0
Check 'Page Down moves by a page' ($afterPage -gt 26 + 10) "focused=$afterPage"
Key 0 @(0x23)
Check 'End reaches last row' ((Focused 0) -eq 100020) "focused=$(Focused 0)"
Key 0 @(0x24)
Check 'Home reaches first row' ((Focused 0) -eq 0) "focused=$(Focused 0)"
Check 'marks unchanged by navigation' ((Selected 0) -eq 5) "selected=$(Selected 0)"

# Typing must not move the cursor or change selection (list type-ahead disabled).
foreach ($c in [int[]][char[]]'file') { [V]::SendMessage($lists[0], 0x102, [IntPtr]$c, [IntPtr]1) | Out-Null }
Check 'typing does not move the cursor' ((Focused 0) -eq 0) "focused=$(Focused 0)"
Check 'typing does not change marks' ((Selected 0) -eq 5) "selected=$(Selected 0)"


$p.CloseMainWindow() | Out-Null
if (-not $p.WaitForExit(5000)) { $p.Kill(); Check 'clean exit' $false 'did not exit' } else { Check 'clean exit' ($p.ExitCode -eq 0) "code=$($p.ExitCode)" }
"failures: $failures"
exit $failures
