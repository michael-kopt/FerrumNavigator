# M7: carrying out a one-way synchronization. Run with pwsh -STA.
# Deleting necessarily passes through the Recycle Bin; every item from the
# fixture is restored from it at the end and removed with the fixture.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'syncrun-fixture'; $dirL = "$fx\left"; $dirR = "$fx\right"
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-syncrun-$PID.ini"
$shell = New-Object -ComObject Shell.Application
function Recycled { @($shell.Namespace(10).Items() | Where-Object { "$($_.ExtendedProperty('System.Recycle.DeletedFrom'))\".StartsWith("$fx\") }) }
function Clean {
    # Links first, so that nothing is ever deleted through them.
    foreach ($link in "$dirL\loop", "$dirR\loop") { if (Test-Path $link) { [IO.Directory]::Delete($link) } }
    Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
}
Clean
$t = [DateTime]::new(2024, 7, 15, 10, 30, 20)
function Put([string]$path, [string]$text, [int]$seconds = 0) { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)); [IO.File]::WriteAllText($path, $text); [IO.File]::SetLastWriteTime($path, $t.AddSeconds($seconds)) }
Put "$dirL\same.txt" 'same'; Put "$dirR\same.txt" 'same'
Put "$dirL\newer.txt" 'new' 60; Put "$dirR\newer.txt" 'old'
Put "$dirL\older.txt" 'old'; Put "$dirR\older.txt" 'newest' 60
Put "$dirL\sly.txt" 'abc'; Put "$dirR\sly.txt" 'abd'
Put "$dirL\Case.txt" 'c'; Put "$dirR\CASE.txt" 'c'
Put "$dirL\kind" 'a file'; Put "$dirR\kind\in.txt" 'in a folder'
Put "$dirL\new\deep\one.txt" 'one'; Put "$dirL\sub\two.txt" 'two'; Put "$dirR\sub\three.txt" 'three'
Put "$dirR\extra\deep\four.txt" 'four'; Put "$dirR\extra\five.txt" 'five'
Put "$dirR\late\six.txt" 'six'
Put "$dirL\edited.txt" 'before' 60; Put "$dirR\edited.txt" 'old'
Put "$dirL\mine.txt" 'left' 60; Put "$dirR\mine.txt" 'right'
[void][IO.Directory]::CreateDirectory("$fx\else"); Put "$fx\else\e.txt" 'elsewhere'
New-Item -ItemType Junction "$dirL\loop" -Target "$fx\else" | Out-Null
(Get-Item "$dirL\new\deep\one.txt").IsReadOnly = $true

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
function Done-Scan { WaitFor { (SStatus) -match 'Proposed|Nothing was' } 20000 }
function Mode([int]$i) { [W]::SendMessage((At 106), 0x14E, [IntPtr]$i, [IntPtr]::Zero) | Out-Null; [W]::SendMessage((SW), 0x111, [IntPtr](0x10000 + 106), (At 106)) | Out-Null }
function Has($lines, [string[]]$want) { @($want | Where-Object { $lines -notcontains $_ }).Count -eq 0 }
function Select-Row([string]$name) { $all = Lines; for ($i = 0; $i -lt $all.Count; $i++) { if ($all[$i].StartsWith("${name}:")) { Key @(0x24) (At 130); Key (@(0x28) * $i) (At 130); return } }; throw "no row $name" }
function Ask { [void](WaitFor { $script:d = [W]::FindWindow('#32770', 'Synchronize folders'); $script:d -ne [IntPtr]::Zero -and (Visible $script:d) }); if ($script:d -eq [IntPtr]::Zero) { '' } else { [W]::Text([W]::GetDlgItem($script:d, 0xFFFF)) } }
function Answer([int]$id) { [W]::PostMessage($script:d, 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 200 }
# Posted, because Windows ignores a simulated click in a window that is not active.
function Press([int]$id) { [W]::PostMessage((Win), 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 150 }
$YES = 6; $NO = 7
function Enabled([int]$id) { [W]::IsWindowEnabled((At $id)) }
# Everything below a side: path, kind, date and hash; links are not entered.
function Tree([string]$side) {
    $found = @{}
    foreach ($item in Get-ChildItem $side -Recurse -Force) {
        $name = $item.FullName.Substring($side.Length + 1)
        $found[$name] = if ($item.LinkType) { "link $($item.Target)" } elseif ($item.PSIsContainer) { 'folder' } else { "$($item.LastWriteTimeUtc.Ticks) $((Get-FileHash $item.FullName).Hash)" }
    }
    $found
}
function Differ([string[]]$except = @()) {
    $a = Tree $dirL; $b = Tree $dirR
    @(@($a.Keys) + @($b.Keys) | Sort-Object -Unique | Where-Object { $a[$_] -ne $b[$_] -and $except -notcontains $_ })
}
function SyncShot([string]$name) { if (-not $Shots) { return }; Assert-TestPath $Shots; $r = New-Object F+RECT; [void][F]::GetWindowRect((SW), [ref]$r); $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow((SW), $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\sync-$name.png"); $g.Dispose(); $b.Dispose() }

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$dirL`"", "`"$dirR`"")
Chord @(0x11, 0x10) 0x53; [void](WaitFor { (SW) -ne [IntPtr]::Zero }); Hide-Same
Check 'nothing can be synchronized before the comparison' (-not (Enabled 121) -and -not (Enabled 122)) 'enabled'
Tick 105 $true; Cmd 1; [void](Done-Scan)
Check 'both ways can be, and says that it is the first time' ((Enabled 121) -and (SStatus) -match 'First time') "status='$(SStatus)'"
Mode 3; $proposed = Lines; $all = $proposed -join '|'
Check 'mirror can be' (Enabled 121) 'disabled'

# Changing rows
Chord @(0x11) 0x41 (SW); Cmd 125
$others = @((Lines) | Where-Object { $_ -notmatch ': Skip$' })
Check 'Ctrl+A and Skip leave nothing to do' ($others.Count -eq 0 -and -not (Enabled 121)) "others=$($others -join ', ')"
Cmd 126
Check 'As proposed brings it all back' (((Lines) -join '|') -eq $all) "lines=$((Lines) -join ', ')"
Select-Row 'extra\deep\four.txt'; Cmd 125; $lines = Lines
Check 'a folder with a skipped file is not deleted' (Has $lines @('extra: Skip', 'extra\deep: Skip', 'extra\five.txt: Delete right')) "lines=$($lines -join ', ')"
Cmd 123; $lines = Lines
Check 'copied the other way, it takes its folders along' (Has $lines @('extra: Copy left', 'extra\deep: Copy left', 'extra\deep\four.txt: Copy left')) "lines=$($lines -join ', ')"
Cmd 126
Select-Row 'kind'; Cmd 122
Check 'a file cannot replace a folder' ((SStatus) -match 'Not possible for 1' -and (Has (Lines) @('kind: Conflict'))) "status='$(SStatus)'"
Select-Row 'same.txt'.Replace('same', 'sly'); Cmd 125; Select-Row 'sly.txt'; Cmd 126
Check 'and all is as proposed again' (((Lines) -join '|') -eq $all) "lines=$((Lines) -join ', ')"
SyncShot 'rows'

# Asking
$before = (Tree $dirR | ConvertTo-Json)
Cmd 121; $text = Ask
Check 'it asks with counts and bytes' ($text -match 'Copy to the right: \d+ items, \d+ B' -and $text -match 'from the right to the Recycle Bin: 7 items' -and $text -match 'replaced: 5, 1 of them by an older one' -and $text -match '1 of them in conflict') "text='$text'"
Write-Host "INFO $($text -replace '\s+', ' ')"
Answer $NO
Check 'No changes nothing' ($before -eq (Tree $dirR | ConvertTo-Json) -and (Enabled 121)) 'changed'

# Changed between the comparison and the start
Cmd 121; [void](Ask)
Put "$dirL\edited.txt" 'after the scan' 90; Put "$dirR\mine.txt" 'my own work' 120; Put "$dirR\late\seven.txt" 'came late'
Answer $YES
Check 'what changed is asked about' ((WaitFor { Shown 132 }) -and [W]::Text((C 100)) -match 'changed') "text='$([W]::Text((C 100)))'"
Check 'the window stays while it runs' ($(Cmd 2; $text = Ask; Answer 2; $text) -match 'Stop that first' -and (SW) -ne [IntPtr]::Zero) "text='$text'"
Start-Sleep -Milliseconds 700 # just after a question answers are ignored
Press 132; [void](WaitFor { Shown 122 } 20000); $report = [W]::Text((C 122))
Check 'and reported' ($report -match 'edited\.txt' -and $report -match 'mine\.txt' -and $report -match 'late - Not deleted.*seven\.txt') "report='$report'"
Press 1; [void](Closed); [void](Done-Scan)
Check 'not overwritten, not deleted' ((Read-Text "$dirR\edited.txt") -eq 'old' -and (Read-Text "$dirR\mine.txt") -eq 'my own work' -and (Read-Text "$dirR\late\six.txt") -eq 'six' -and (Read-Text "$dirR\late\seven.txt") -eq 'came late') 'changed'
Check 'the rest is done, and what is left is listed' ((SStatus) -match '^NOT EVERYTHING WAS DONE' -and (Has (Lines) @('edited.txt: Copy right', 'mine.txt: Copy right', 'late: Delete right', 'late\seven.txt: Delete right')) -and (Rows2) -eq 7) "status='$(SStatus)' lines=$((Lines) -join ', ')"
$rest = Differ
Check 'hashes agree but for those' (-not (Compare-Object $rest @('edited.txt', 'mine.txt', 'late', 'late\six.txt', 'late\seven.txt', 'kind', 'kind\in.txt'))) "differ=$($rest -join ', ')"
Check 'the link was copied as a link' ((Get-Item "$dirR\loop").LinkType -eq 'Junction') 'not a link'
$bin = @(Recycled | ForEach-Object Name)
Check 'deleted items are in the Recycle Bin, a folder in one piece' ($bin.Count -eq 2 -and $bin -contains 'extra' -and ($bin -match '^three')) "bin=$($bin -join ', ')"

# Again: now everything
Cmd 121; [void](Ask); Answer $YES
Check 'the second time it finishes by itself' ((WaitFor { (SStatus) -match '^Synchronized\. .*Proposed' } 20000) -and (Win) -eq [IntPtr]::Zero) "status='$(SStatus)'"
$rest = Differ @('kind', 'kind\in.txt')
Check 'both trees have the same hashes and dates' ($rest.Count -eq 0) "differ=$($rest -join ', ')"
Check 'the conflict was left alone' ((Read-Text "$dirR\kind\in.txt") -eq 'in a folder' -and (Read-Text "$dirL\kind") -eq 'a file') 'changed'

# Stopped midway, with much to delete
[void][IO.Directory]::CreateDirectory("$fx\big1"); [void][IO.Directory]::CreateDirectory("$fx\big2")
Put "$fx\big1\a.txt" 'first'; foreach ($i in 1..40) { Put "$fx\big2\old$i.txt" "$i" }
[IO.File]::Create("$fx\big1\b.bin").Close(); & fsutil sparse setflag "$fx\big1\b.bin" | Out-Null; $s = [IO.File]::OpenWrite("$fx\big1\b.bin"); $s.SetLength(6GB); $s.Close()
Put "$fx\big2\b.bin" 'the old one'
Tick 105 $false; SetF 101 "$fx\big1"; SetF 102 "$fx\big2"; Cmd 1; [void](Done-Scan)
Cmd 121; [void](Ask); Answer $YES
Check 'progress shows' (WaitFor { (Shown 120) -and (Test-Path "$fx\big2\a.txt") }) 'no progress'
if ($Shots) { Shot 'sync-progress' }
Press 2; [void](WaitFor { Shown 122 } 10000); $report = [W]::Text((C 122)); $Shots = "${TestRoot}out"; Shot 'stopped'
Check 'Stop says what was not started' ($report -match '^Stopped\. 1 of 4\d changes was made') "report='$report'"
Press 1; [void](Closed); [void](Done-Scan)
Check 'the old file is whole, nothing half done is left, nothing was deleted' ((Read-Text "$fx\big2\b.bin") -eq 'the old one' -and (Temps) -eq 0 -and @(Get-ChildItem "$fx\big2" -Filter 'old*').Count -eq 40) "temps=$(Temps)"
Check 'what is left shows' ((SStatus) -match 'copy 1 right .*delete 40 right, 1 the same') "status='$(SStatus)'"
Remove-Item "$fx\big1\b.bin"; Put "$fx\big1\b.bin" 'small now' 60; Cmd 1; [void](Done-Scan)
Cmd 121; [void](Ask); $sw = [Diagnostics.Stopwatch]::StartNew(); Answer $YES
Check 'and can be done later' ((WaitFor { (SStatus) -match '^Synchronized\. .*no differences, 2 the same' } 30000)) "status='$(SStatus)'"
Write-Host "INFO 1 copy and 40 single deletions in $($sw.ElapsedMilliseconds) ms"
Check 'deleting takes the focus from no one' ([W]::GetForegroundWindow() -eq (SW)) "front=$([V]::Title([W]::GetForegroundWindow()))"
Cmd 2
Check 'Esc closes the window again' (WaitFor { (SW) -eq [IntPtr]::Zero }) 'open'
Check 'no job record is left' (@(Get-ChildItem "$TestWork\jobs" -ErrorAction SilentlyContinue).Count -eq 0) 'left'
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally {
    if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
    foreach ($item in Recycled) { $item.InvokeVerb('undelete') }
    [void](WaitFor { @(Recycled).Count -eq 0 } 10000)
}
$ErrorActionPreference = 'Continue'
Check 'every recycled test item was restored from the bin' (@(Recycled).Count -eq 0) 'left in the bin'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if (Test-Path "$TestWork\sync") { Remove-Item "$TestWork\sync" -Recurse }
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
