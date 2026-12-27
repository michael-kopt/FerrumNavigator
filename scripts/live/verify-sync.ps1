# M7: Ctrl+Shift+S compares two folder trees. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'sync-fixture'; $dirL = "$fx\left"; $dirR = "$fx\right"
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-sync-$PID.ini"
function Unlock { if (Test-Path "$dirL\closed") { & icacls "$dirL\closed" /remove:d "*S-1-1-0" /Q | Out-Null } }
function Clean {
    Unlock
    # The link first, so that nothing is ever deleted through it.
    if (Test-Path "$dirL\loop") { [IO.Directory]::Delete("$dirL\loop") }
    Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
}
Clean
New-Item -ItemType Directory "$dirL\sub\deep", "$dirR\sub", "$dirR\extra", "$dirL\closed", "$dirR\closed" -Force | Out-Null
$t = [DateTime]::new(2024, 7, 15, 10, 30, 20)
function Put([string]$path, [string]$text, [int]$seconds = 0) { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)); [IO.File]::WriteAllText($path, $text); [IO.File]::SetLastWriteTime($path, $t.AddSeconds($seconds)) }
Put "$dirL\same.txt" 'same'; Put "$dirR\same.txt" 'same' 2
Put "$dirL\newer.txt" 'new' 60; Put "$dirR\newer.txt" 'old'
Put "$dirL\older.txt" 'old'; Put "$dirR\older.txt" 'newest' 60
Put "$dirL\size.txt" 'a'; Put "$dirR\size.txt" 'ab'
Put "$dirL\sly.txt" 'abc'; Put "$dirR\sly.txt" 'abd'
Put "$dirL\Case.txt" 'c'; Put "$dirR\CASE.txt" 'c'
Put "$dirL\sub\deep\one.txt" 'one'; Put "$dirR\sub\two.tmp" 'two'
Put "$dirR\extra\three.txt" 'three'
Put "$dirR\closed\hidden.txt" 'must not look missing'
New-Item -ItemType Junction "$dirL\loop" -Target $dirL | Out-Null
foreach ($i in 1..100) { foreach ($side in 'big1', 'big2') { [void][IO.Directory]::CreateDirectory("$fx\$side\d$i") }; foreach ($j in 1..100) { foreach ($side in 'big1', 'big2') { [IO.File]::Create("$fx\$side\d$i\f$j.txt").Close() } } }
foreach ($side in 'huge1', 'huge2') { [void][IO.Directory]::CreateDirectory("$fx\$side"); [IO.File]::Create("$fx\$side\big.bin").Close(); & fsutil sparse setflag "$fx\$side\big.bin" | Out-Null; $s = [IO.File]::OpenWrite("$fx\$side\big.bin"); $s.SetLength(24GB); $s.Close() }
foreach ($i in 1..50) { [IO.File]::WriteAllText("$fx\big1\d$i\f7.txt", 'changed') }
function Prints { (Get-ChildItem $dirL, $dirR -Recurse -File | Where-Object FullName -notmatch '\\loop\\' | ForEach-Object { "$($_.FullName)|$($_.LastWriteTimeUtc.Ticks)|$((Get-FileHash $_.FullName).Hash)" }) -join "`n" }
$before = Prints
& icacls "$dirL\closed" /deny "*S-1-1-0:(RD)" /Q | Out-Null

function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function SW { [V]::FindWindowW('FerrumSync', [IntPtr]::Zero) }
function At([int]$id) { [W]::GetDlgItem((SW), $id) }
function SetF([int]$id, [string]$text) { [W]::SetText((At $id), 0x0C, [IntPtr]::Zero, $text) | Out-Null }
function Tick([int]$id, [bool]$on) { [W]::SendMessage((At $id), 0xF1, [IntPtr][int]$on, [IntPtr]::Zero) | Out-Null }
function Cmd([int]$id) { [W]::PostMessage((SW), 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 100 }
function SStatus { [V]::Part((At 131), 0) }
function Rows2 { [int][W]::SendMessage((At 130), 0x1004, 0, 0) }
function Lines { if ((Rows2) -gt 0) { @(0..((Rows2) - 1) | ForEach-Object { $i = $_; $c = @(0, 3, 6, 7 | ForEach-Object { [F]::Item((At 130), $i, $_) }); ("$(if ($c[0]) { $c[0] } else { $c[2] }): $(if ($c[1] -eq '=') { '=' } else { ($c[3] -split ': ')[0] })" -replace '[^\x20-\x7E]', '' -replace '\s+', ' ').Trim() }) } }
# As before the window showed equal files too
function Hide-Same { Tick 107 $false; Cmd 107 }
function Scan-Now { Cmd 1; [void](WaitFor { (SStatus) -match 'Proposed|Nothing was' } 20000) }
function Mode([int]$i) { [W]::SendMessage((At 106), 0x14E, [IntPtr]$i, [IntPtr]::Zero) | Out-Null; [W]::SendMessage((SW), 0x111, [IntPtr](0x10000 + 106), (At 106)) | Out-Null }
function Has($lines, [string[]]$want) { @($want | Where-Object { ($lines | ForEach-Object Trim) -notcontains $_ }).Count -eq 0 }
function SyncShot([string]$name) { if (-not $Shots) { return }; Assert-TestPath $Shots; $r = New-Object F+RECT; [void][F]::GetWindowRect((SW), [ref]$r); $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow((SW), $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\sync-$name.png"); $g.Dispose(); $b.Dispose() }
$SYNC = 42
if (-not $Shots) { $Shots = "${TestRoot}out" }
Add-Type 'using System;using System.Runtime.InteropServices;public static class Z{[DllImport("user32.dll")]public static extern bool IsZoomed(IntPtr h);[DllImport("user32.dll")]public static extern bool GetCursorPos(out long p);[DllImport("user32.dll")]public static extern bool SetCursorPos(int x,int y);[DllImport("user32.dll")]public static extern void mouse_event(uint f,int x,int y,uint d,UIntPtr e);}'
function In-Front { WaitFor { [W]::GetForegroundWindow() -eq (SW) } 3000 }

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$dirL`"", "`"$dirR`"")
Chord @(0x11, 0x10) 0x53
Check 'Ctrl+Shift+S opens the window with both folders' ((WaitFor { (SW) -ne [IntPtr]::Zero }) -and [W]::Text((At 101)) -eq $dirL -and [W]::Text((At 102)) -eq $dirR) "left='$([W]::Text((At 101)))'"
Check 'it is maximized and in front' ([Z]::IsZoomed((SW)) -and (In-Front)) 'no'
Check 'only what is marked can be chosen when something is marked' (-not [W]::IsWindowEnabled((At 109))) 'enabled'
Hide-Same
Chord @() 0x0D (SW); [void](WaitFor { (SStatus) -match 'Proposed' }); $lines = Lines
$want = 'newer.txt: Copy right', 'older.txt: Copy left', 'size.txt: Conflict', 'Case.txt: Skip', 'closed: Skip', 'loop: Copy right', 'sub\deep: Copy right', 'sub\deep\one.txt: Copy right', 'sub\two.tmp: Copy left', 'extra: Copy left', 'extra\three.txt: Copy left'
Check 'Enter compares both trees' ((Has $lines $want) -and $lines.Count -eq $want.Count) "lines=$($lines -join ', ')"
Check 'the status sums up, unreadable first' ((SStatus) -match '^1 not readable\. Files found: 9 \(Identical: 3, Different: 3, Unique left: 1, Unique right: 2\)\. Proposed: copy 4 right .*copy 4 left .*1 conflict, 2 skipped, 2 the same') "status='$(SStatus)'"
Write-Host "INFO $(SStatus)"
SyncShot 'both'
Mode 3; $lines = Lines
Check 'mirror to the right proposes to delete there' (Has $lines @('newer.txt: Copy right', 'older.txt: Copy right', 'size.txt: Copy right', 'sub\two.tmp: Delete right', 'extra: Delete right', 'extra\three.txt: Delete right')) "lines=$($lines -join ', ')"
Check 'but never what the unreadable folder hides' (-not ($lines -match 'hidden') -and (Has $lines @('closed: Skip'))) "lines=$($lines -join ', ')"
SyncShot 'mirror'
Mode 1; $lines = Lines
Check 'update to the right leaves the right side''s own files' (Has $lines @('newer.txt: Copy right', 'older.txt: Skip', 'extra: Skip', 'size.txt: Conflict')) "lines=$($lines -join ', ')"
Mode 0; Tick 107 $true; Cmd 107; $lines = Lines
Check 'the same files can be shown too' (Has $lines @('same.txt: =', 'sly.txt: =')) "lines=$($lines -join ', ')"
Tick 107 $false; Cmd 107; Tick 105 $true; SetF 103 '*|*.tmp;extra\'; Scan-Now; $lines = Lines
Check 'by contents, and with a mask' ((Has $lines @('sly.txt: Conflict')) -and -not ($lines -match 'extra|two')) "lines=$($lines -join ', ')"
Tick 104 $false; Scan-Now
Check 'without subfolders' (-not ((Lines) -match 'sub|closed|loop')) "lines=$((Lines) -join ', ')"
SetF 102 "$dirL\sub"; [W]::PostMessage((SW), 0x111, [IntPtr]1, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 500
$d = [W]::FindWindow('#32770', 'Synchronize folders'); $text = [W]::Text([W]::GetDlgItem($d, 0xFFFF)); [W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 200
Check 'a folder inside the other is refused' ($text -match 'inside the other' -and (Rows2) -eq 0) "text='$text'"

# As in Total Commander: what is shown, the sign, and what is ignored
SetF 102 $dirR; SetF 103 '*'; Tick 104 $true; Tick 105 $false; Tick 107 $true; Cmd 107; Scan-Now; $all = Lines; SyncShot 'like-tc'
Tick 115 $false; Cmd 115; $lines = Lines
Check 'without duplicates only single items' ((Has $lines @('sub\two.tmp: Copy left')) -and -not ($lines -match '^(newer|same)')) "lines=$($lines -join ', ')"
Tick 115 $true; Cmd 115; Tick 112 $false; Cmd 112; Tick 113 $false; Cmd 113; $lines = Lines
Check 'the arrows and signs hide their rows' ((Has $lines @('older.txt: Copy left', 'same.txt: =')) -and -not ($lines -match 'Copy right|Conflict|Skip')) "lines=$($lines -join ', ')"
Tick 112 $true; Cmd 112; Tick 113 $true; Cmd 113
Check 'and show them again' ((Lines) -join '|' -eq ($all -join '|')) "lines=$((Lines) -join ', ')"
Tick 108 $true; Cmd 108; $lines = Lines
Check 'Asymmetric makes the right like the left' ((Has $lines @('older.txt: Copy right', 'extra: Delete right')) -and [int][W]::SendMessage((At 106), 0x147, 0, 0) -eq 3) "lines=$($lines -join ', ')"
SyncShot 'asymmetric'
Tick 108 $false; Cmd 108; Tick 111 $true; Scan-Now; $lines = Lines
Check 'without dates only the size counts' (Has $lines @('newer.txt: =', 'older.txt: Conflict', 'size.txt: Conflict')) "lines=$($lines -join ', ')"
Tick 111 $false; Scan-Now
$row = [array]::FindIndex([string[]]@(Lines), [Predicate[string]]{ param($l) $l -like 'newer.txt*' })
$r = New-Object F+RECT; [void][F]::GetWindowRect((At 130), [ref]$r); $w = 0; 0..2 | ForEach-Object { $w += [int][W]::SendMessage((At 130), 0x101D, $_, 0) }
$h1 = ([int][W]::SendMessage((At 130), 0x1040, 11, -1) -shr 16) - ([int][W]::SendMessage((At 130), 0x1040, 10, -1) -shr 16)
$head = New-Object F+RECT; [void][F]::GetWindowRect([IntPtr][W]::SendMessage((At 130), 0x101F, 0, 0), [ref]$head)
[void](In-Front); [void][Z]::SetCursorPos($r.L + $w + 20, [int]($head.B + $h1 * ($row + 0.5))); Start-Sleep -Milliseconds 100
[Z]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [Z]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300
Check 'a click on the sign turns it around' (Has (Lines) @('newer.txt: Copy left')) "row=$row height=$h1 lines=$((Lines) -join ', ')"
Tick 105 $false; Tick 107 $false; Cmd 107

# 20,000 files
SetF 101 "$fx\big1"; SetF 102 "$fx\big2"; SetF 103 '*'; Tick 104 $true; Tick 105 $false
$sw = [Diagnostics.Stopwatch]::StartNew(); Cmd 1; [void](WaitFor { (SStatus) -match 'Proposed' } 20000); $took = $sw.ElapsedMilliseconds
Check '20,000 files are compared' ((SStatus) -match '9.950 the same|9950 the same' -and (Rows2) -eq 50) "status='$(SStatus)' rows=$(Rows2)"
Write-Host "INFO 20,000 files in $took ms"
Tick 105 $true; SetF 101 "$fx\huge1"; SetF 102 "$fx\huge2"; Cmd 1; [void](WaitFor { (SStatus) -match "Esc stops" }); Cmd 2
Check 'Esc stops, and the list says that it is incomplete' ((WaitFor { (SStatus) -match '^INCOMPLETE, stopped' }) -and (SW) -ne [IntPtr]::Zero) "status='$(SStatus)'"
Cmd 2
Check 'Esc again closes' (WaitFor { (SW) -eq [IntPtr]::Zero }) 'open'
Key @(0x24, 0x28); Key @(0x2D); Later $SYNC; [void](WaitFor { (SW) -ne [IntPtr]::Zero })
Check 'from the menu it is in front too' ((In-Front) -and [Z]::IsZoomed((SW))) "front=$([W]::GetForegroundWindow())"
$can = [W]::IsWindowEnabled((At 109)); Tick 109 $true; Scan-Now; $lines = @(Lines); $name = (($lines[0] -split ':')[0] -split '\\')[0]
Check 'only the marked item is compared' ($can -and $lines.Count -gt 0 -and @($lines | Where-Object { $_ -notlike "$name*" }).Count -eq 0) "enabled=$can lines=$($lines -join ', ')"
Quit
Check 'the window goes with the main window' (WaitFor { (SW) -eq [IntPtr]::Zero }) 'open'
Unlock
Check 'no file was changed' ($before -eq (Prints)) 'changed'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if (Test-Path "$TestWork\sync") { Remove-Item "$TestWork\sync" -Recurse }
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
