# M4: Ctrl+B branch view. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'branch-fixture'
$L = "$fx\left"; $R = "$fx\right"
function Unlock { if (Test-Path "$L\closed") { & icacls "$L\closed" /remove:d "*S-1-1-0" /Q | Out-Null } }
function Clean {
    Unlock
    # The link first, so that nothing is ever deleted through it.
    if (Test-Path "$L\loop") { [IO.Directory]::Delete("$L\loop") }
    Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
}
Clean
New-Item -ItemType Directory "$L\a", "$L\b\deep", "$L\closed", $R, "$fx\big\a", "$fx\big\b" -Force | Out-Null
foreach ($n in 'a\same.txt', 'b\same.txt', 'b\deep\only.txt', 'b\deep\old.txt', 'closed\hidden.txt', 'skip.tmp', 'top.txt') { Set-Content "$L\$n" "left $n" -NoNewline }
New-Item -ItemType Junction "$L\loop" -Target $L | Out-Null
& icacls "$L\closed" /deny "*S-1-1-0:(RD)" /Q | Out-Null
foreach ($n in 'a', 'b') { Set-Content "$fx\big\$n\same.txt" "big $n" -NoNewline }
$many = 6000
foreach ($i in 1..$many) { $d = [IO.Directory]::CreateDirectory("$fx\big\n$i"); [IO.File]::WriteAllText("$($d.FullName)\file.txt", 'x') }
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-branch-$PID.ini"

function Act([int]$action) { [W]::SendMessage($script:main, 0x111, [IntPtr](3000 + $action), [IntPtr]::Zero) | Out-Null }
function Later([int]$action) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $action), [IntPtr]::Zero) | Out-Null }
$BranchView = 35; $BranchOptions = 36; $Copy = 27; $BySize = 8; $ByName = 5; $Rename = 34; $DeleteForGood = 33
function Status { [W]::Text($script:statusL) }
function PathText { [W]::Text($script:pathL) }
function Rows { @(0..((Count) - 1) | ForEach-Object { "$([F]::Item($listL, $_, 5))|$([F]::Item($listL, $_, 0))" }) }
function Scanned { WaitFor { (Status) -notmatch 'scanning' } 20000 }
function Prompt([string]$text) {
    $e = Ctl 4 0
    [W]::SetText($e, 0x0C, [IntPtr]::Zero, $text) | Out-Null
    [W]::PostMessage($e, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 300
}

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")
$listL = $script:listL; $listR = Ctl 1 1; $main = $script:main
$header = [W]::SendMessage($listL, 0x101F, 0, 0)
function Columns { [int][W]::SendMessage($header, 0x1200, 0, 0) }

# In and out
Goto 'top'; $before = Focused; $rowsBefore = Count
Chord @(0x11) 0x42; [void](Scanned)
$rows = Rows
Check 'Ctrl+B lists every file below, with its folder' (($rows -contains 'a|same') -and ($rows -contains 'b|same') -and ($rows -contains 'b\deep|only') -and ($rows -contains '|top')) "rows=$($rows -join ', ')"
Check 'no folders, and nothing through the link' ($rows.Count -eq 7) "rows=$($rows -join ', ')"
Check 'a Folder column appears' ((Columns) -eq 6) "columns=$(Columns)"
Check 'the unreadable folder and the link are reported' ((Status) -match '^INCOMPLETE, 1 folder not readable' -and (Status) -match '1 link not followed') "status='$(Status)'"
Check 'the path bar says branch view' ((PathText) -match 'branch view') "path='$(PathText)'"
Chord @(0x11) 0x42; [void](WaitFor { (Columns) -eq 5 }); Wait
Check 'Ctrl+B again returns to the folder and the cursor' ((Count) -eq $rowsBefore -and (Focused) -eq $before -and (PathText) -notmatch 'branch view') "rows=$(Count)/$rowsBefore cursor=$(Focused)/$before"
Chord @(0x11) 0x42; [void](Scanned); Key @(0x24); Chord @() 0x08; [void](WaitFor { (Columns) -eq 5 }); Wait
Check 'so does Backspace' ((Focused) -eq $before -and (PathText) -match 'left$') "cursor=$(Focused) path='$(PathText)'"

# Options
Act $BranchOptions; Prompt 'lots'; $d = Dialog
Check 'a wrong level is explained' ($d -ne [IntPtr]::Zero) 'no message'
if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 200 }
Prompt '1|*.tmp;closed\'; [void](Scanned)
$rows = Rows
Check 'levels and exclusions limit the list' ($rows.Count -eq 4 -and -not ($rows -match 'deep|skip')) "rows=$($rows -join ', ')"
Check 'the status is complete then' ((Status) -match '^All subfolders') "status='$(Status)'"
Act $BranchOptions; Prompt '|closed\'; [void](Scanned)

# Files with one name, copied flat and with folders
Goto 'same'; Key @(0x2D); Key @(0x2D)
Later $Copy; [void](WaitFor { Shown 101 })
Check 'the copy offers to keep folders' ((Shown 108) -and [W]::Text((C 100)) -match '2 items') "text='$([W]::Text((C 100)))'"
Shot 'branch-ask'
Click 1; [void](WaitFor { Shown 114 })
Check 'flat, the second file with that name is held back' ((Shown 114) -and [W]::Text((C 100)) -match 'same name' -and @(Get-ChildItem $R -Recurse).Count -eq 0) "text='$([W]::Text((C 100)))'"
Shot 'branch-same'
Click 114
Check 'Keep folders copies both' ((Closed) -and (Read-Text "$R\a\same.txt") -eq 'left a\same.txt' -and (Read-Text "$R\b\same.txt") -eq 'left b\same.txt') 'missing'
Check 'the marks are gone' (WaitFor { (Status) -notmatch 'marked|selected' }) "status='$(Status)'"
Goto 'only'; Later $Copy; [void](WaitFor { Shown 101 }); Click 1
Check 'one file alone goes flat' ((Closed) -and (Read-Text "$R\only.txt") -eq 'left b\deep\only.txt') 'missing'

# Rename and delete reach the file in its own folder
Goto 'old'; Act $Rename; Prompt 'new.txt'
Check 'a rename stays in the file''s folder' ((WaitFor { Test-Path "$L\b\deep\new.txt" }) -and -not (Test-Path "$L\b\deep\old.txt")) 'not renamed'
Check 'and the list follows, cursor included' (WaitFor { [F]::Item($listL, (Focused), 0) -eq 'new' -and [F]::Item($listL, (Focused), 5) -eq 'b\deep' -and -not ((Rows) -match 'old') }) "rows=$((Rows) -join ', ')"
Later $DeleteForGood; $d = Dialog
if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) | Out-Null }
Check 'a delete does too' ((WaitFor { -not (Test-Path "$L\b\deep\new.txt") }) -and (WaitFor { -not ((Rows) -match 'new') }) -and (Test-Path "$L\b\deep\only.txt")) "rows=$((Rows) -join ', ')"
Act $BranchView; [void](WaitFor { (Columns) -eq 5 }); Wait
Check 'back in the folder at the same file' ((Focused) -eq $before) "cursor=$(Focused)/$before"
Quit

# A long scan: exit check of the plan
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
# Through a share: a scan on a fast disk would be over before the checks act.
$slow = To-Share "$fx\big"
Launch @("`"$slow`"", "`"$R`"")
$listL = $script:listL; $main = $script:main; $header = [W]::SendMessage($listL, 0x101F, 0, 0)
Goto 'n42'; $before = [F]::Item($listL, (Focused), 0); $rowBefore = Focused
Act $BranchView; Key @(0x1B)
Check 'Esc stops a scan and keeps what was found' ((Status) -match '^INCOMPLETE, stopped' -and (Count) -lt $many + 3) "status='$(Status)' rows=$(Count)"
Start-Sleep -Milliseconds 300; $kept = Count; Start-Sleep -Milliseconds 300
Check 'nothing arrives afterwards' ((Count) -eq $kept) "rows=$kept then $(Count)"
Act $BranchView; Wait
Check 'the folder is back at once' ([F]::Item($listL, (Focused), 0) -eq $before) "cursor='$([F]::Item($listL, (Focused), 0))'"
$sw = [Diagnostics.Stopwatch]::StartNew()
Act $BranchView
[void](WaitFor { (Count) -gt 2 })
Act $BySize; Act $ByName; Char 'same'; Key @(0x2D); Key @(0x2D)
$during = Status; $marksAt = $sw.ElapsedMilliseconds
Later $Copy; [void](WaitFor { Shown 108 }); $asked = [W]::Text((C 100))
[void](Scanned)
Check 'sorted and marked while scanning' ($during -match 'INCOMPLETE, scanning' -and $during -match '2 ') "status='$during' after $marksAt ms"
Check 'the question says that the list is not complete' ($asked -match 'list is incomplete') "text='$asked'"
Check 'later arrivals do not join' ($asked -match '2 items' -and [W]::Text((C 100)) -match '2 items') "text='$asked'"
[W]::PostMessage((C 108), 0x00F5, 0, 0) | Out-Null
[W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$R\both\") | Out-Null; Start-Sleep -Milliseconds 150; Click 1
Check 'both are copied with their folders' ((Closed) -and (WaitFor { (Read-Text "$R\both\a\same.txt") -eq 'big a' -and (Read-Text "$R\both\b\same.txt") -eq 'big b' }) -and @(Get-ChildItem "$R\both" -Recurse -File).Count -eq 2) 'missing'
Act $BranchView; Wait
Check 'leaving returns to the original place and cursor' ([F]::Item($listL, (Focused), 0) -eq $before -and (Focused) -eq $rowBefore -and (PathText) -match 'big$') "cursor='$([F]::Item($listL, (Focused), 0))' path='$(PathText)'"
Act $BranchView; Quit
$stateFile = $env:FERRUM_SETTINGS -replace '\.ini$', '-state.ini'
Check 'a branch view is not saved as the place' (-not ((Get-Content $stateFile) -match 'sort=folder') -and (Get-Content $stateFile -Raw) -match 'branch=') 'settings'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
