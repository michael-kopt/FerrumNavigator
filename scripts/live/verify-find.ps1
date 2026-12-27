# Slice 7: Alt+F7 find files, driven through messages and keys.
param([string]$Exe, [string]$Root, [string]$Shot)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
$src = Get-Content (Join-Path $PSScriptRoot 'verify-viewer.ps1')
# Reuse the viewer script's setup: verify-m2's helpers, Launch, and [V].
$setup = (($src -join "`n") -split '(?m)^\$failures = 0')[0] -replace 'param\([^)]*\)', '' -replace '(?m)^Assert-TestPath \$Root', '' -replace '(?m)^\. \(Join-Path .*guard\.ps1.*$', '' -replace '\$PSScriptRoot', "'$PSScriptRoot'"
Invoke-Expression $setup
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class F {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr read);
    [DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr written);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    // LVM_GETITEMTEXTW with an LVITEMW and buffer in the list's process.
    public static string Item(IntPtr list, int row, int column) {
        uint pid; GetWindowThreadProcessId(list, out pid);
        var proc = OpenProcess(0x0038, false, pid);
        var mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)4096, 0x3000, 0x04);
        var item = new byte[88];
        BitConverter.GetBytes(column).CopyTo(item, 8);
        BitConverter.GetBytes((long)mem + 128).CopyTo(item, 24);
        BitConverter.GetBytes(1000).CopyTo(item, 32);
        UIntPtr n; WriteProcessMemory(proc, mem, item, (UIntPtr)88, out n);
        int len = (int)SendMessageW(list, 0x1073, (IntPtr)row, mem);
        var buf = new byte[2000];
        ReadProcessMemory(proc, (IntPtr)((long)mem + 128), buf, (UIntPtr)2000, out n);
        VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000); CloseHandle(proc);
        return Encoding.Unicode.GetString(buf, 0, Math.Max(0, Math.Min(len, 999)) * 2);
    }
}
"@
$failures = 0
$fx = Join-Path $Root 'find-fixture'
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$fx\sub\deep", "$fx\reports" -Force | Out-Null
Set-Content "$fx\alpha.txt" 'hello world' -NoNewline
Set-Content "$fx\beta.log" 'HELLO there' -NoNewline
Set-Content "$fx\sub\gamma.txt" 'nothing here' -NoNewline
Set-Content "$fx\sub\deep\delta.rs" 'fn hello() {}' -NoNewline
[IO.File]::WriteAllText("$fx\wide.txt", "Grüße", [Text.UnicodeEncoding]::new($false, $true))
$big = New-Object byte[] (200KB); [Text.Encoding]::ASCII.GetBytes('needle').CopyTo($big, $big.Length - 6)
[IO.File]::WriteAllBytes("$fx\big.bin", $big)

$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-find-$PID.ini"
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Invoke-Expression $helpers
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"")

function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function Chord([int[]]$mods, [int]$key, $to = $script:main) {
    # Real input goes to whatever window is in front: never send it elsewhere.
    $wasFront = [W]::GetForegroundWindow() -eq $to
    if (-not [W]::Front($to)) { Start-Sleep -Milliseconds 300; if (-not [W]::Front($to)) { throw "not in front: input not sent" } }
    if (-not $wasFront) { Start-Sleep -Milliseconds 400 }
    Start-Sleep -Milliseconds 100
    foreach ($m in $mods) { [W]::keybd_event($m, 0, 0, [UIntPtr]::Zero) }
    [W]::keybd_event($key, 0, 1, [UIntPtr]::Zero)
    [W]::keybd_event($key, 0, 3, [UIntPtr]::Zero)
    foreach ($m in $mods) { [W]::keybd_event($m, 0, 2, [UIntPtr]::Zero) }
    Start-Sleep -Milliseconds 200
}
$pathL = Ctl 0 0
function FindWin { [V]::FindWindowW('FerrumFind', [IntPtr]::Zero) }
function Field([int]$id) { [W]::GetDlgItem((FindWin), $id) }
function SetField([int]$id, [string]$text) { [W]::SetText((Field $id), 0x0C, [IntPtr]::Zero, $text) | Out-Null }
function SetCheck([int]$id, [bool]$on) { [W]::SendMessage((Field $id), 0x00F1, [IntPtr][int]$on, [IntPtr]::Zero) | Out-Null }
function FStatus { [V]::Part([W]::GetDlgItem((FindWin), 131), 0) }
function Results { $l = Field 130; [int][W]::SendMessage($l, 0x1004, 0, 0) }
function Names {
    $l = Field 130; $n = Results
    @(0..($n - 1) | Where-Object { $n -gt 0 } | ForEach-Object { [F]::Item($l, $_, 0) }) | Sort-Object
}
# Posted, so the keys go through the window's dialog handling.
function PostKey([IntPtr]$target, [int]$vk) {
    [W]::PostMessage($target, 0x100, [IntPtr]$vk, [IntPtr]1) | Out-Null
    [W]::PostMessage($target, 0x101, [IntPtr]$vk, [IntPtr]0xC0000001) | Out-Null
}
function WaitDone { Start-Sleep -Milliseconds 150; $sw = [Diagnostics.Stopwatch]::StartNew()
    while ((FStatus) -match '^Searching' -and $sw.ElapsedMilliseconds -lt 20000) { Start-Sleep -Milliseconds 50 }
    Start-Sleep -Milliseconds 100 }
function Search([string]$names, [string]$text = '', [bool]$case = $false) {
    SetField 104 $names; SetField 106 $text; SetCheck 107 $case
    Enter-Names; WaitDone
}
# Real keys, as typed: Alt+N moves to the names field, Enter starts.
function Enter-Names { Chord @(0x12) 0x4E (FindWin); Chord @() 0x0D (FindWin) }
function Later-Feed { [W]::PostMessage((Field 122), 0x00F5, 0, 0) | Out-Null }
function Count { [int][W]::SendMessage($listL, 0x1004, 0, 0) }
function PanelRows { @(0..((Count) - 1) | ForEach-Object { "$([F]::Item($listL, $_, 5))|$([F]::Item($listL, $_, 0))" }) }
function WaitFeed([int]$rows) { $sw = [Diagnostics.Stopwatch]::StartNew(); while (((Count) -ne $rows -or [W]::Text($pathL) -notmatch 'found:') -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 50 }; Start-Sleep -Milliseconds 100; (Count) -eq $rows }
function Dialog { $d = [W]::FindWindow('#32770', 'Find files'); if ($d -ne [IntPtr]::Zero -and (Visible $d)) { $d } else { [IntPtr]::Zero } }

Chord @(0x12) 0x76; Start-Sleep -Milliseconds 400
$win = FindWin
Check 'Alt+F7 opens the find window' ($win -ne [IntPtr]::Zero -and (Visible $win)) "win=$win"
Check '"Search in" is the active panel folder' ([W]::Text((Field 101)) -eq $fx) "root='$([W]::Text((Field 101)))'"
Check 'the names field has the focus' ([W]::Focus($win) -eq (Field 104)) "focus=$([W]::Focus($win))"

Search '*.txt'
Check 'Enter in a field searches subfolders by mask' (((Names) -join ',') -eq 'alpha.txt,gamma.txt,wide.txt') "names=$((Names) -join ',') status='$(FStatus)'"
Check 'the status line sums up' ((FStatus) -match '^3 found in 4 folders') "status='$(FStatus)'"
Check 'the folder column shows where' ([F]::Item((Field 130), 1, 1) -like "$fx*") "folder='$([F]::Item((Field 130), 1, 1))'"
Search '*' 'hello'
Check 'text search ignores case' (((Names) -join ',') -eq 'alpha.txt,beta.log,delta.rs') "names=$((Names) -join ',')"
if ($Shot) {
    Add-Type -AssemblyName System.Drawing
    [F]::SetThreadDpiAwarenessContext([IntPtr]::new(-4)) | Out-Null
    $r = New-Object F+RECT; [F]::GetWindowRect($win, [ref]$r) | Out-Null
    $bmp = New-Object System.Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [System.Drawing.Graphics]::FromImage($bmp); $dc = $g.GetHdc()
    [F]::PrintWindow($win, $dc, 2) | Out-Null; $g.ReleaseHdc($dc); $bmp.Save($Shot); $g.Dispose(); $bmp.Dispose()
}
Search '*' 'hello' $true
Check 'match case' (((Names) -join ',') -eq 'alpha.txt,delta.rs') "names=$((Names) -join ',')"
Search '' 'grüße'
Check 'text in UTF-16 files' (((Names) -join ',') -eq 'wide.txt') "names=$((Names) -join ',')"
Search '*.bin' 'needle'
Check 'text at the end of a 200 KB file' (((Names) -join ',') -eq 'big.bin') "names=$((Names) -join ',')"
Search 'rep'
Check 'a plain word finds folders too' (((Names) -join ',') -eq 'reports') "names=$((Names) -join ',')"
Check 'folders show <DIR>' ([F]::Item((Field 130), 0, 2) -eq '<DIR>') "size='$([F]::Item((Field 130), 0, 2))'"
SetField 109 '100k'; Search ''
Check 'size at least 100k' (((Names) -join ',') -eq 'big.bin') "names=$((Names) -join ',')"
SetField 109 ''; SetField 111 '0'; Search ''
Check 'size at most 0' ((Results) -eq 0) "names=$((Names) -join ',')"
SetField 111 ''; SetField 113 '1h'; Search '*.rs'
Check 'modified in the last hour' (((Names) -join ',') -eq 'delta.rs') "names=$((Names) -join ',')"
SetField 113 ''; SetField 115 '1h'; Search '*.rs'
Check 'modified more than an hour ago: none' ((Results) -eq 0) "names=$((Names) -join ',')"
SetField 115 ''; SetCheck 102 $false; Search '*.txt'
Check 'without subfolders' (((Names) -join ',') -eq 'alpha.txt,wide.txt') "names=$((Names) -join ',')"
SetCheck 102 $true

SetField 109 'ten'; Enter-Names; Start-Sleep -Milliseconds 400
$d = Dialog
Check 'a bad size is reported' ($d -ne [IntPtr]::Zero) 'no message'
if ($d -ne [IntPtr]::Zero) { PostKey $d 0x0D; Start-Sleep -Milliseconds 300 }
Check 'and its field gets the focus' ([W]::Focus($win) -eq (Field 109)) "focus=$([W]::Focus($win))"
SetField 109 ''

Search 'delta'
$list = Field 130
Check 'the list has the focus after a search' ([W]::Focus($win) -eq $list) "focus=$([W]::Focus($win))"
PostKey $list 0x72; Start-Sleep -Milliseconds 500
Check 'F3 views the result' ((Viewer) -ne [IntPtr]::Zero) 'no viewer'
if ((Viewer) -ne [IntPtr]::Zero) { [W]::PostMessage((Viewer), 0x10, 0, 0) | Out-Null; Start-Sleep -Milliseconds 300 }
PostKey $list 0x0D; Start-Sleep -Milliseconds 700; Wait
Check 'Enter goes to the file in the active panel' ([W]::Text($pathL) -eq "$fx\sub\deep") "path='$([W]::Text($pathL))'"
$row = Focused
Check 'with the cursor on it' ($row -ge 0 -and [F]::Item($listL, $row, 0) -match '^delta') "row=$row text='$([F]::Item($listL, $row, 0))'"
Check 'and the main window in front' ([W]::GetForegroundWindow() -eq $main) "front=$([W]::GetForegroundWindow())"
Chord @(0x12) 0x76; Start-Sleep -Milliseconds 400
Check 'Alt+F7 brings back the same window and results' ((FindWin) -eq $win -and (Results) -eq 1) "win=$(FindWin) results=$(Results)"
Check 'with the new folder to search in' ([W]::Text((Field 101)) -eq "$fx\sub\deep") "root='$([W]::Text((Field 101)))'"

# Feed to panel: the results become a panel list with the usual commands
New-Item -ItemType Directory "$fx\out" -Force | Out-Null
Set-Content "$fx\sub\alpha.txt" 'second alpha' -NoNewline
SetField 101 $fx; Search 'alpha.txt'
Later-Feed
$statusL = Ctl 2 0
Check 'Feed to panel lists the results with their folders' ((WaitFeed 3) -and ((PanelRows) -join ',') -eq '|[..],|alpha,sub|alpha') "rows=$((PanelRows) -join ',')"
Check 'the path bar says what was looked for' ([W]::Text($pathL) -match 'found: alpha\.txt') "path='$([W]::Text($pathL))'"
Check 'the status says search results' ([W]::Text($statusL) -match '^Search results') "status='$([W]::Text($statusL))'"
Check 'the main window is in front with the list focused' ([W]::GetForegroundWindow() -eq $main -and [W]::Focus($main) -eq $listL) 'elsewhere'
Key @(0x24); Key @(0x28); Key @(0x2D); Key @(0x2D)
[W]::PostMessage($main, 0x111, [IntPtr]3027, [IntPtr]::Zero) | Out-Null
$t = [IntPtr]::Zero; $sw = [Diagnostics.Stopwatch]::StartNew()
while ($sw.ElapsedMilliseconds -lt 5000) { $t = [V]::FindWindowW('FerrumTransfer', [IntPtr]::Zero); if ($t -ne [IntPtr]::Zero -and (Visible ([W]::GetDlgItem($t, 108)))) { break }; Start-Sleep -Milliseconds 50 }
Check 'F5 copies the marked results' ([W]::Text([W]::GetDlgItem($t, 100)) -match '2 items') "text='$([W]::Text([W]::GetDlgItem($t, 100)))'"
[W]::PostMessage([W]::GetDlgItem($t, 108), 0x00F5, 0, 0) | Out-Null
[W]::SetText([W]::GetDlgItem($t, 101), 0x0C, [IntPtr]::Zero, "$fx\out\") | Out-Null; Start-Sleep -Milliseconds 200
[W]::PostMessage([W]::GetDlgItem($t, 1), 0x00F5, 0, 0) | Out-Null
$sw.Restart(); while (-not (Test-Path "$fx\out\sub\alpha.txt") -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 50 }
Start-Sleep -Milliseconds 400
Check 'with their folders kept' ((Test-Path "$fx\out\alpha.txt") -and (Get-Content "$fx\out\sub\alpha.txt" -Raw -ErrorAction Ignore) -eq 'second alpha') 'missing'
Check 'the copies do not join the list' ((Count) -eq 3) "rows=$((PanelRows) -join ',')"
Key @(0x08); Start-Sleep -Milliseconds 300; Wait
Check 'Backspace returns to the folder and file before' ([W]::Text($pathL) -eq "$fx\sub\deep" -and [F]::Item($listL, (Focused), 0) -match '^delta') "path='$([W]::Text($pathL))' cursor='$([F]::Item($listL, (Focused), 0))'"
Chord @(0x12) 0x76; Start-Sleep -Milliseconds 400
SetField 101 "$($TestRoot.TrimEnd('\'));$(To-Share $TestRoot.TrimEnd('\'))"; SetCheck 102 $false; Search '*'; Later-Feed; Start-Sleep -Milliseconds 300
$d = Dialog
Check 'results of two drives are refused with a reason' ($d -ne [IntPtr]::Zero) 'no message'
if ($d -ne [IntPtr]::Zero) { PostKey $d 0x0D; Start-Sleep -Milliseconds 300 }
SetCheck 102 $true

# A long search, stopped with Esc.
SetField 101 $TestFixtures; SetField 104 '*'; SetField 106 'no-such-text-anywhere'
Enter-Names; Start-Sleep -Milliseconds 300
$during = FStatus
PostKey (Field 130) 0x1B; WaitDone
Check 'progress shows while searching' ($during -match '^Searching') "status='$during'"
Check 'Esc stops a running search' ((FStatus) -match 'Stopped') "status='$(FStatus)'"
Check 'the window stays open' ((FindWin) -eq $win) "win=$(FindWin)"
PostKey (Field 130) 0x1B; Start-Sleep -Milliseconds 300
Check 'Esc again closes it' ((FindWin) -eq [IntPtr]::Zero) "win=$(FindWin)"
Check 'the app is still responsive' ($p.Responding -and -not $p.HasExited) 'not responding'

} finally { if ($p -and -not $p.HasExited) { $p.Kill() } }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 800
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
