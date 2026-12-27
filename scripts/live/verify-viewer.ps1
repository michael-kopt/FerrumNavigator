# Slice 5: F3 viewer and F4 editor, driven through messages.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
$src = Get-Content (Join-Path $PSScriptRoot 'verify-m2.ps1')
$head = (($src -join "`n") -split '(?m)^# Settings of its own')[0] -replace 'param\([^)]*\)', '' -replace '(?m)^Assert-TestPath \$Fixture', '' -replace '(?m)^\. \(Join-Path .*guard\.ps1.*$', ''
$helpers = @'
function Ctl([int]$part, [int]$side) { [W]::GetDlgItem($script:main, 100 + $part * 10 + $side) }
function Key([int[]]$keys, $target = $script:listL) { foreach ($k in $keys) { [W]::SendMessage($target, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null } }
function Char([string]$text) { foreach ($ch in $text.ToCharArray()) { [W]::SendMessage($script:listL, 0x100, [IntPtr][int][char]::ToUpper($ch), [IntPtr]1) | Out-Null; [W]::SendMessage($script:listL, 0x102, [IntPtr][int]$ch, [IntPtr]1) | Out-Null } }
function Focused { [int][W]::SendMessage($script:listL, 0x100C, [IntPtr]-1, [IntPtr]1) }
function Visible($h) { [W]::IsWindowVisible($h) }
function Wait { $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([W]::Text($script:statusL) -match 'loading' -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 150 }
function Launch([string[]]$arguments) {
    $script:p = Start-Process $Exe -ArgumentList $arguments -PassThru
    Start-Sleep -Milliseconds 1500; $script:p.Refresh(); $script:main = $script:p.MainWindowHandle
    $script:listL = Ctl 1 0; $script:statusL = Ctl 2 0
    Wait
}
function Quit { $script:p.CloseMainWindow() | Out-Null; if (-not $script:p.WaitForExit(5000)) { $script:p.Kill() } }
'@
Invoke-Expression $head
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class V {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowW(string c, IntPtr t);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, StringBuilder l);
    [DllImport("user32.dll")] public static extern int GetScrollPos(IntPtr h, int bar);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr read);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    // SB_GETTEXTW is not marshalled across processes: use a buffer in the target.
    public static string Part(IntPtr status, int part) {
        if (status == IntPtr.Zero) return "";
        uint pid; GetWindowThreadProcessId(status, out pid);
        var proc = OpenProcess(0x0038, false, pid);
        var mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)2048, 0x3000, 0x04);
        int len = (int)SendMessageW(status, 0x040D, (IntPtr)part, mem) & 0xFFFF;
        var buf = new byte[2048]; UIntPtr read;
        ReadProcessMemory(proc, mem, buf, (UIntPtr)2048, out read);
        VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000); CloseHandle(proc);
        return Encoding.Unicode.GetString(buf, 0, Math.Min(len, 1000) * 2);
    }
    public static string Title(IntPtr h) { var b = new StringBuilder(512); GetWindowTextW(h, b, 512); return b.ToString(); }
}
"@
$failures = 0
$Fixture = Join-Path $Root 'viewer-fixture'
Remove-Item $Fixture -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$Fixture\sub" -Force | Out-Null
Set-Content "$Fixture\text.txt" -Value ((1..5000 | ForEach-Object { "line $_" }) -join "`r`n") -Encoding utf8NoBOM
[IO.File]::WriteAllBytes("$Fixture\data.bin", [byte[]](0..255 + 0..255))
[IO.File]::WriteAllText("$Fixture\wide.txt", "Grüße`r`nzweite Zeile`r`n", [Text.UnicodeEncoding]::new($false, $true))
$w = [IO.StreamWriter]::new("$Fixture\huge.log"); $line = 'x' * 100
for ($i = 0; $i -lt 600000; $i++) { $w.WriteLine("$i $line") }; $w.WriteLine('NEEDLE-AT-END'); $w.Close()
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-viewer-$PID.ini"
Set-Content $env:FERRUM_SETTINGS -Value "version=1`neditor=cmd.exe /c copy %1 edited.copy`nend`n"
Invoke-Expression $helpers
Launch @("`"$Fixture`"")
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function Status($part) { [V]::Part([W]::GetDlgItem((Viewer), 1), $part) }
function VKey([int[]]$keys) { foreach ($k in $keys) { [W]::SendMessage((Viewer), 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null }; Start-Sleep -Milliseconds 50 }
function Goto($prefix) { Key @(0x24); Char $prefix; Start-Sleep -Milliseconds 100 }
function CloseViewer { if ((Viewer) -ne [IntPtr]::Zero) { VKey @(0x1B); Start-Sleep -Milliseconds 200 } }
function WaitSearch { $sw = [Diagnostics.Stopwatch]::StartNew(); while ((Status 0) -match 'Searching' -and $sw.ElapsedMilliseconds -lt 15000) { Start-Sleep -Milliseconds 50 } }

Goto 'text'; $before = Focused
Key @(0x72)   # F3
$v = Viewer
Check 'F3 opens a viewer for the cursor file' ($v -ne [IntPtr]::Zero -and [V]::Title($v) -like '*text.txt - Viewer') "title='$([V]::Title($v))'"
Check 'text is detected as UTF-8 and wrapped' ((Status 1) -eq 'Text · UTF-8 · Wrap') "status='$(Status 1)'"
VKey @(0x23)  # End
Check 'End shows the end of the file' ((Status 2) -eq '100%' -and [V]::GetScrollPos($v, 1) -gt 9000) "percent='$(Status 2)' pos=$([V]::GetScrollPos($v, 1))"
VKey @(0x24)
Check 'Home returns to the start' ([V]::GetScrollPos($v, 1) -eq 0) "pos=$([V]::GetScrollPos($v, 1))"
VKey @(0x22); $page = [V]::GetScrollPos($v, 1)
Check 'PageDown scrolls' ($page -gt 0) "pos=$page"
VKey @(0x48)
Check 'H switches to hex' ((Status 1) -like 'Hex*') "status='$(Status 1)'"
VKey @(0x48, 0x45)
Check 'E changes the encoding' ((Status 1) -like 'Text · UTF-16 LE*') "status='$(Status 1)'"
VKey @(0x45, 0x45, 0x45, 0x57)
Check 'W turns wrapping off' ((Status 1) -eq 'Text · UTF-8') "status='$(Status 1)'"
VKey @(0x76)  # F7
$edit = [W]::GetDlgItem($v, 3)
Check 'F7 shows the find field' (Visible $edit) "visible=$(Visible $edit)"
[W]::SetText($edit, 0x0C, [IntPtr]::Zero, 'LINE 4000') | Out-Null
[W]::SendMessage($edit, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 100; WaitSearch
$pos = [V]::GetScrollPos($v, 1)
Check 'Enter finds the text, ignoring case, and scrolls to it' (-not (Visible $edit) -and $pos -gt 7500 -and $pos -lt 8200) "pos=$pos status='$(Status 0)'"
VKey @(0x72); WaitSearch
Check 'F3 past the last match continues from the start' ((Status 0) -eq 'Continued from the start' -and [V]::GetScrollPos($v, 1) -eq $pos) "status='$(Status 0)' pos=$([V]::GetScrollPos($v, 1))"
[W]::SendMessage($v, 0x100, [IntPtr]0x76, [IntPtr]1) | Out-Null
[W]::SetText($edit, 0x0C, [IntPtr]::Zero, 'no such text') | Out-Null
[W]::SendMessage($edit, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 100; WaitSearch
Check 'missing text is reported' ((Status 0) -eq '“no such text” not found' -and [V]::GetScrollPos($v, 1) -eq $pos) "status='$(Status 0)'"
[W]::SendMessage($v, 0x100, [IntPtr]0x76, [IntPtr]1) | Out-Null
[W]::SetText($edit, 0x0C, [IntPtr]::Zero, 'line 1') | Out-Null
[W]::SendMessage($edit, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 100; WaitSearch
$first = [V]::GetScrollPos($v, 1)
VKey @(0x72); WaitSearch; VKey @(0x72); WaitSearch
Check 'F3 repeats the search forward' ([V]::GetScrollPos($v, 1) -ge $first -and (Status 0) -notmatch 'not found') "pos=$([V]::GetScrollPos($v, 1)) status='$(Status 0)'"
CloseViewer
Check 'Esc closes the viewer' ((Viewer) -eq [IntPtr]::Zero) 'still open'
Check 'the panel keeps its cursor' ((Focused) -eq $before) "focused=$(Focused) before=$before"

Goto 'data'; Key @(0x72)
Check 'binary data opens as hex' ((Status 1) -like 'Hex*') "status='$(Status 1)'"
CloseViewer
Goto 'wide'; Key @(0x72)
Check 'UTF-16 with a byte-order mark is detected' ((Status 1) -like 'Text · UTF-16 LE*') "status='$(Status 1)'"
CloseViewer

Goto 'huge'
$ws = (Get-Process -Id $p.Id).PrivateMemorySize64
$sw = [Diagnostics.Stopwatch]::StartNew(); Key @(0x72); $open = $sw.ElapsedMilliseconds
Check "a $([math]::Round((Get-Item "$Fixture\huge.log").Length / 1MB)) MB file opens at once" ($open -lt 500) "took $open ms"
$sw.Restart(); VKey @(0x23); $end = $sw.ElapsedMilliseconds
Check 'End in the large file is immediate' ($end -lt 300 -and (Status 2) -eq '100%') "took $end ms, '$(Status 2)'"
VKey @(0x24)
$sw.Restart(); [W]::SendMessage((Viewer), 0x100, [IntPtr]0x76, [IntPtr]1) | Out-Null
$edit = [W]::GetDlgItem((Viewer), 3)
[W]::SetText($edit, 0x0C, [IntPtr]::Zero, 'needle-at-end') | Out-Null
[W]::SendMessage($edit, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 50; WaitSearch
Check "search through the large file finds the end ($($sw.ElapsedMilliseconds) ms)" ((Status 2) -eq '100%' -and (Status 0) -notmatch 'not found|Search') "status='$(Status 0)' '$(Status 2)'"
$grown = ((Get-Process -Id $p.Id).PrivateMemorySize64 - $ws) / 1MB
Check 'memory stays bounded' ($grown -lt 40) "grew $([math]::Round($grown)) MB"
CloseViewer

Goto 'sub'; Key @(0x72); Start-Sleep -Milliseconds 200
Check 'F3 on a folder opens nothing' ((Viewer) -eq [IntPtr]::Zero) 'a viewer opened'

$lock = [IO.File]::Open("$Fixture\text.txt", 'Open', 'ReadWrite', 'None')
Goto 'text'; $before = Focused
[W]::PostMessage($listL, 0x100, [IntPtr]0x72, [IntPtr]1) | Out-Null
$dialog = [IntPtr]::Zero; $sw.Restart()
while ($dialog -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 3000) { $dialog = [W]::FindWindow('#32770', 'Ferrum Navigator'); Start-Sleep -Milliseconds 50 }
Check 'a locked file reports an error' ($dialog -ne [IntPtr]::Zero -and (Viewer) -eq [IntPtr]::Zero) 'no dialog'
if ($dialog -ne [IntPtr]::Zero) { [W]::SendMessage($dialog, 0x0010, 0, 0) | Out-Null; Start-Sleep -Milliseconds 200 }
Check '...and keeps the cursor' ((Focused) -eq $before) "focused=$(Focused) before=$before"
$lock.Close()

Goto 'wide'; Key @(0x73)   # F4
$sw.Restart(); while (-not (Test-Path "$Fixture\edited.copy") -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 100 }
Check 'F4 starts the configured editor with the file' ((Test-Path "$Fixture\edited.copy") -and (Get-FileHash "$Fixture\edited.copy").Hash -eq (Get-FileHash "$Fixture\wide.txt").Hash) 'no copy made'
Quit

Set-Content $env:FERRUM_SETTINGS -Value "version=1`neditor=no-such-editor.exe`nend`n"
Launch @("`"$Fixture`"")
Goto 'wide'; [W]::PostMessage($listL, 0x100, [IntPtr]0x73, [IntPtr]1) | Out-Null
$dialog = [IntPtr]::Zero; $sw.Restart()
while ($dialog -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 5000) { $dialog = [W]::FindWindow('#32770', 'Ferrum Navigator'); Start-Sleep -Milliseconds 50 }
Check 'a missing editor is reported' ($dialog -ne [IntPtr]::Zero) 'no dialog'
if ($dialog -ne [IntPtr]::Zero) { [W]::SendMessage($dialog, 0x0010, 0, 0) | Out-Null; Start-Sleep -Milliseconds 200 }
Goto 'text'; Key @(0x72)
$viewer = Viewer
Quit
Check 'closing the main window closes its viewers' ($p.HasExited -and -not [W]::IsWindowVisible($viewer)) "exited=$($p.HasExited)"
if (-not $p.HasExited) { $p.Kill() }
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $Fixture -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
