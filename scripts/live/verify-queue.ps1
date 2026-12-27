# The copy window's options, the queue, background transfers and the progress
# window; also the brackets around folders. Run it in the virtual machine
# (run-vm.ps1 -Names queue).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'queue-fixture'; $out = Join-Path $TestRoot 'out'; $L = "$fx\left"; $R = "$fx\right"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$L\folder\none", "$L\folder\deep", "$R\one", "$R\two", "$R\three" -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.log', 'folder\in.txt', 'folder\in.log', 'folder\none\x.log', 'folder\deep\y.txt', 'locked.txt', 'zeta.txt') { Set-Content "$L\$n" "left $n" -NoNewline }
$block = [byte[]]::new(16MB); [Random]::new(5).NextBytes($block)
$s = [IO.File]::Create("$L\vast.bin"); 1..160 | ForEach-Object { $s.Write($block, 0, $block.Length) }; $s.Dispose()
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-queue-$PID.ini"
Set-Content $env:FERRUM_SETTINGS "version=1`ntheme=light`nend`n"

function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
function Picture($h, $name) { $r = Rect $h; $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $b.Save("$out\$name.png"); $g.Dispose(); $b.Dispose() }
function Cmd([int]$id) { [void][W]::PostMessage($main, 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 350 }
function Box([int]$id) { [int][W]::SendMessage((C $id), 0xF0, 0, 0) -eq 1 }
function Put([int]$id, [string]$text) { [W]::SetText((C $id), 0x0C, [IntPtr]::Zero, $text) | Out-Null }
function Rule([int]$n) { [void][W]::SendMessage((C 160), 0x14E, [IntPtr]$n, [IntPtr]0) }
function Bg { $h = [D]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, 'FerrumBackground', [NullString]::Value); if ($h -ne [IntPtr]::Zero -and (Visible $h)) { $h } else { [IntPtr]::Zero } }
function BgItem([int]$row, [int]$column) { [F]::Raw([W]::GetDlgItem((Bg), 100), $row, $column) }
function BarHwnd { [W]::GetDlgItem($main, 3055) }
function Bar { Visible (BarHwnd) }
function BarText { [W]::Text((BarHwnd)) }
function BarClick { [W]::PostMessage((BarHwnd), 0xF5, 0, 0) | Out-Null; [void](WaitFor { (Bg) -ne [IntPtr]::Zero }); Start-Sleep -Milliseconds 300 }
function BgRows { if ((Bg) -eq [IntPtr]::Zero) { 0 } else { [int][W]::SendMessage([W]::GetDlgItem((Bg), 100), 0x1004, 0, 0) } }
function BgClick([int]$id) { [W]::PostMessage([W]::GetDlgItem((Bg), $id), 0xF5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 250 }
function Tree([string]$p) { (Get-ChildItem $p -Recurse -File | ForEach-Object { $_.FullName.Substring($p.Length + 1) } | Sort-Object) -join '|' }
function Clear-Right {
    foreach ($i in [IO.Directory]::GetFiles($R, '*', 'AllDirectories')) { [IO.File]::SetAttributes($i, 'Normal'); [IO.File]::Delete($i) }
    foreach ($i in [IO.Directory]::GetDirectories($R)) { [IO.Directory]::Delete($i, $true) }
    foreach ($i in 'one', 'two', 'three') { [void][IO.Directory]::CreateDirectory("$R\$i") }; Start-Sleep -Milliseconds 500 }

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")
$listL = $script:listL; $listR = Ctl 1 1; $main = $script:main

Write-Host "INFO fixture made, $([int]((Get-Date) - (Get-Process -Id $PID).StartTime).TotalSeconds) s"
# Names
$names = @(0..3 | ForEach-Object { [F]::Raw($listL, $_, 0) }) -join ' '
Check 'folders are in brackets' ($names -match '^\[\.\.\] \[folder\] alpha') "names='$names'"
Goto 'folder'; Check 'typing a name still finds a folder' ([F]::Item($listL, (Focused), 0) -eq 'folder') 'not found'
foreach ($try in 1..10) { if ([W]::Front($main)) { break }; Start-Sleep -Milliseconds 300 }
Choose 4011; Picture $main 'queue-light'
Choose 4002; Picture $main 'queue-dark'
# One color all the way down and across the end of the name column.
$whole = Rect $main; $li = Rect $listL; $end = $li.L - $whole.L + 1 + [int][W]::SendMessage($listL, 0x101D, [IntPtr]0, [IntPtr]0)
$b = [Drawing.Bitmap]::new("$out\queue-dark.png"); $seen = @(foreach ($x in ($end - 3)..($end + 2)) { foreach ($y in ($li.B - $whole.T - 60), ($li.B - $whole.T - 100)) { $b.GetPixel($x, $y).ToArgb() } }) | Sort-Object -Unique; $b.Dispose()
Check 'no line between name and extension in Dark' (@($seen).Count -eq 1) "colors=$(@($seen).Count) at $end"
# A marked file keeps its yellow under the cursor.
Goto 'alpha'; Key @(0x2D); Goto 'alpha'; Start-Sleep -Milliseconds 300; Picture $main 'queue-marked'
$b = [Drawing.Bitmap]::new("$out\queue-marked.png"); $top = $li.T - $whole.T; $teal = 0; $yellow = 0
foreach ($y in $top..($top + 200)) { $c = $b.GetPixel($end - 30, $y); if ($c.R -ne 0 -or [Math]::Abs($c.G - 128) -gt 6 -or $c.G -ne $c.B) { continue }; $teal++; foreach ($x in ($li.L - $whole.L + 24)..($li.L - $whole.L + 110)) { $c = $b.GetPixel($x, $y); if ($c.R -gt 200 -and $c.G -gt 180 -and $c.B -lt 90) { $yellow++ } } }; $b.Dispose()
Check 'a marked file under the cursor stays yellow' ($teal -gt 8 -and $yellow -gt 20) "rows=$teal yellow=$yellow"
Key @(0x2D); Goto 'folder'
Choose 4009
Choose 4011; Choose 4013
Check 'the menu turns brackets off' ([F]::Raw($listL, 1, 0) -eq 'folder' -and [F]::Raw($listL, 0, 0) -eq '..') "name='$([F]::Raw($listL, 1, 0))'"
Choose 4013

# The question
Goto 'folder'; Key @(0x2D); Goto 'alpha'; Key @(0x2D); Goto 'beta'; Key @(0x2D)
Chord @() 0x74; [void](WaitFor { Shown 101 })
Check 'what is chosen is counted' ([W]::Text((C 154)) -match '2 files, 1 folder$') "text='$([W]::Text((C 154)))'"
Check 'the advanced options are hidden at first' (-not (Shown 160) -and -not (Shown 156)) 'shown'
Picture (Win) 'queue-ask'; Click 157
Check 'the advanced options are there' ((Shown 160) -and (Shown 162) -and (Shown 163) -and (Shown 107)) 'hidden'
Check 'copying to marked folders needs some' (-not [W]::IsWindowEnabled((C 164))) 'enabled'
Picture (Win) 'queue-ask-all'
$tall = (Rect (Win)).B - (Rect (Win)).T; Click 157
Check 'they can be hidden' (-not (Shown 160) -and (Rect (Win)).B - (Rect (Win)).T -lt $tall - 100) 'still there'
Click 157
Chord @() 0x76 (Win); $typed = [W]::Text((C 101))
Check 'F7 adds a new folder' ($typed -eq "$R\New folder\") "text='$typed'"
Put 101 "$R\made\"; Put 152 '*.txt'; Click 1; [void](Closed)
Check 'only files of the type are copied' (WaitFor { (Tree "$R\made") -eq 'alpha.txt|folder\deep\y.txt|folder\in.txt' }) "files='$(Tree "$R\made")'"
Check 'no folder without one' (-not (Test-Path "$R\made\folder\none")) 'made'

# Overwriting by rule
Set-Content "$R\alpha.txt" 'right' -NoNewline
Open 'alpha' 0x74
Check 'the path typed before is offered' ([int][W]::SendMessage((C 101), 0x146, 0, 0) -eq 1) "count=$([int][W]::SendMessage((C 101), 0x146, 0, 0))"
Rule 2; Click 1; $quiet = Closed
Check 'Skip all asks nothing and changes nothing' ($quiet -and (Read-Text "$R\alpha.txt") -eq 'right') "closed=$quiet text='$(Read-Text "$R\alpha.txt")'"
(Get-Item "$R\alpha.txt").IsReadOnly = $true
Open 'alpha' 0x74; Rule 1; Click 163; Click 1; $quiet = Closed
Check 'a read-only file is replaced on request' ($quiet -and (WaitFor { (Read-Text "$R\alpha.txt") -eq 'left alpha.txt' })) "closed=$quiet text='$(Read-Text "$R\alpha.txt")'"
Open 'alpha' 0x74; Rule 6; Click 1; [void](Closed)
Check 'Keep both renames the copy' (WaitFor { Test-Path "$R\alpha (2).txt" }) 'missing'
$lock = [IO.File]::Open("$L\locked.txt", 'Open', 'Read', 'None')
Open 'locked' 0x74; Click 162; Click 1; $told = (WaitFor { Shown 122 }) -and [W]::Text((C 122)) -match 'locked.txt'; $lock.Dispose()
Check 'a file that cannot be read is skipped and named' $told 'no report'
if (Shown 122) { Click 1 }; [void](Closed)

# Saved options
Open 'alpha' 0x74; Rule 3; Click 102; Click 161; Chord @() 0x1B (Win); [void](Closed)
Open 'alpha' 0x74
Check 'saved options come back' ([int][W]::SendMessage((C 160), 0x147, 0, 0) -eq 3 -and (Box 102) -and -not (Box 162)) "rule=$([int][W]::SendMessage((C 160), 0x147, 0, 0))"
Rule 0; Click 102; Click 161; Chord @() 0x1B (Win); [void](Closed)
Check 'and are in the settings file' (WaitFor { (Get-Content $env:FERRUM_SETTINGS -Raw) -match 'copy_options=ask\r?\n' }) 'missing'

# To all marked folders of the other panel
Clear-Right
Chord @() 0x09; Key @(0x24) $listR; Key @(0x28) $listR; Key @(0x2D) $listR; Key @(0x2D) $listR; Chord @() 0x09
Open 'alpha' 0x74; $on = [W]::IsWindowEnabled((C 164)); Click 164; Click 1
Check 'every marked folder gets a copy' ($on -and (WaitFor { (Tree $R) -eq 'one\alpha.txt|three\alpha.txt' })) "enabled=$on files='$(Tree $R)'"
[void](Closed)

# Progress, pause, background and queue
Open 'vast' 0x74; Click 1
$seen = WaitFor { Shown 120 } 8000; Start-Sleep -Milliseconds 500; if (Shown 146) { Click 146 }
Check 'progress shows, and can be paused' ($seen -and (WaitFor { [W]::Text((C 121)) -match 'paused' })) "seen=$seen text='$([W]::Text((C 121)))'"
$a = [W]::Text((C 145)); Start-Sleep -Milliseconds 700; $b = [W]::Text((C 145))
Check 'a paused copy stands still' ($a -eq $b -and $a -match '^[\d,.]+ M / 2[,.]?560[.,]0 M$') "before='$a' after='$b'"
Check 'percent, files and paths are there' ([W]::Text((C 142)) -match '^\d+ %$' -and [W]::Text((C 144)) -eq '0 / 1' -and [W]::Text((C 140)) -match '^From: .*vast\.bin$' -and [W]::Text((C 141)) -match '^To: ') "files='$([W]::Text((C 144)))' from='$([W]::Text((C 140)))'"
Click 146; Start-Sleep -Milliseconds 350
$speed = WaitFor { [W]::Text((C 121)) -match '^Copy: [\d.,]+ M/s' } 2000; $line = [W]::Text((C 121)); if (Shown 120) { Picture (Win) 'queue-progress' }
Click 146
Check 'Resume goes on, with the speed' $speed "text='$line'"
Click 147
Check 'Background shows a bar in the main window' ((WaitFor { Bar }) -and (BarText) -match '^Copy: \d+ %, paused .*vast\.bin to ' -and (Bg) -eq [IntPtr]::Zero) "text='$(BarText)'"
Start-Sleep -Milliseconds 500; Picture $main 'queue-bar'; BarClick
Check 'a click on it opens the list' ((WaitFor { (BgRows) -eq 1 }) -and (Win) -eq [IntPtr]::Zero -and (BgItem 0 3) -match 'paused') "rows=$(BgRows)"
BgClick 2
Check 'the bar stays when the list is closed' ((WaitFor { (Bg) -eq [IntPtr]::Zero }) -and (Bar)) 'gone'
Check 'the panels keep the keyboard' (WaitFor { [W]::Focus($main) -eq $listL }) 'lost'; BarClick
Open 'zeta' 0x74; Chord @() 0x71 (Win)
Check 'F2 puts a copy into the queue' ((WaitFor { (BgRows) -eq 2 }) -and (BgItem 1 3) -eq 'waiting' -and -not (Test-Path "$R\zeta.txt")) "rows=$(BgRows) state='$(BgItem 1 3)'"
Open 'alpha' 0x74; Chord @() 0x71 (Win); [void](WaitFor { (BgRows) -eq 3 }); Picture (Bg) 'queue-list'
[void][W]::SendMessage([W]::GetDlgItem((Bg), 100), 0x100, [IntPtr]0x23, [IntPtr]1); Start-Sleep -Milliseconds 400; BgClick 102
Check 'Start now does not wait' ((WaitFor { Test-Path "$R\alpha.txt" }) -and -not (Test-Path "$R\zeta.txt")) 'not started, or the wrong one'
[void](WaitFor { (BgRows) -eq 2 }); [void][W]::SendMessage([W]::GetDlgItem((Bg), 100), 0x100, [IntPtr]0x24, [IntPtr]1); Start-Sleep -Milliseconds 400; BgClick 103
Check 'its window can be shown again' ((WaitFor { Shown 120 }) -and [W]::Text((C 121)) -match 'paused') 'not shown'
Click 146
Check 'the next one starts after it' ((WaitFor { Test-Path "$R\zeta.txt" } 40000) -and (Get-Item "$R\vast.bin").Length -eq 2560MB) 'not started, or too early'
Check 'the list and the bar go by themselves' ((Closed) -and (WaitFor { (Bg) -eq [IntPtr]::Zero -and -not (Bar) })) 'still there'
Check 'nothing is left behind' ((Temps) -eq 0) "temps=$(Temps)"

# Cancel, and exit with something in the queue
Clear-Right
Open 'vast' 0x74; Chord @() 0x71 (Win); [void](WaitFor { Bar }); BarClick; [void](WaitFor { (BgRows) -eq 1 -and (BgItem 0 3) -match '%' }); BgClick 101
Open 'zeta' 0x74; Chord @() 0x71 (Win); [void](WaitFor { (BgRows) -eq 2 })
[W]::PostMessage($main, 0x10, 0, 0) | Out-Null; $d = Dialog
Check 'exit asks while something waits' ($d -ne [IntPtr]::Zero) 'no question'
if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 6), 0xF5, 0, 0) | Out-Null }
Check 'and stops all, also a paused one' ($p.WaitForExit(8000) -and -not (Test-Path "$R\zeta.txt") -and -not (Test-Path "$R\vast.bin") -and (Temps) -eq 0) "exited=$($p.HasExited) temps=$(Temps)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" } finally {
    if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
    Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
    Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
}
exit $failures
